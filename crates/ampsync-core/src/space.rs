//! Disk-space policy shared by the CLI, the MCP server and the desktop (D21): the check before a
//! download starts and the wait when the disk fills up during one.
//!
//! Pure functions, so they can be tested without a disk or a SharePoint. Wording and volume labels
//! belong to the front ends.

use std::io;
use std::time::Duration;

/// Space to keep free on top of what the download needs (1 GiB), so the volume is not left at
/// zero and other programs keep working.
pub const MARGIN: u64 = 1 << 30;

/// While waiting on a full disk: free space is looked at this often.
pub const RECHECK_EVERY: Duration = Duration::from_secs(15);

/// While waiting on a full disk: this much more free space than at the moment the disk filled up
/// is enough to try again, even if the whole download would still not fit.
pub const PROGRESS_STEP: u64 = 1 << 30;

/// Whether `needed` bytes (plus the margin) fit into `free`; otherwise how many more bytes have
/// to be freed.
pub fn shortfall(needed: u64, free: u64) -> Option<u64> {
    let want = needed.saturating_add(MARGIN);
    want.checked_sub(free).filter(|s| *s > 0)
}

/// The download does not fit: the numbers behind the refusal. `missing` includes the margin, so
/// freeing exactly that much passes the check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotEnoughSpace {
    pub needed: u64,
    pub free: u64,
    pub missing: u64,
}

/// The check before the download starts. `free` is the result of asking the OS; when it cannot
/// say, the download is allowed (a failed lookup must not block a working disk) and the real
/// "disk full" handling still applies. `needed == 0` and `ignore` always pass.
pub fn check_before_start(needed: u64, free: &io::Result<u64>, ignore: bool) -> Result<(), NotEnoughSpace> {
    if ignore || needed == 0 {
        return Ok(());
    }
    let Ok(free) = free else {
        return Ok(());
    };
    match shortfall(needed, *free) {
        None => Ok(()),
        Some(missing) => Err(NotEnoughSpace {
            needed,
            free: *free,
            missing,
        }),
    }
}

/// What to do about a disk that filled up: remembers the numbers from the `disk_full` event and
/// decides, from the free space seen later, when trying again makes sense.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskWait {
    needed: u64,
    free_when_full: u64,
}

impl DiskWait {
    pub fn new(needed: u64, free_when_full: u64) -> Self {
        DiskWait {
            needed,
            free_when_full,
        }
    }

    /// True when a retry is worth it:
    /// - everything that is left fits now (needed plus the margin) and free space has grown
    ///   since the disk filled up, or
    /// - at least [`PROGRESS_STEP`] more is free than when it filled up: enough to make real
    ///   progress, after which the job simply pauses again if the disk fills a second time.
    ///
    /// Free space that has not grown at all never triggers a retry on its own (some volumes
    /// report free space but still refuse writes, for example under a quota, and retrying every
    /// few seconds would achieve nothing); a manual retry forces it.
    pub fn ready(&self, free_now: u64) -> bool {
        let grown = free_now.saturating_sub(self.free_when_full);
        let all_fits = free_now >= self.needed.saturating_add(MARGIN);
        (all_fits && grown > 0) || grown >= PROGRESS_STEP
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn fits_with_the_margin() {
        assert_eq!(shortfall(10 * GIB, 11 * GIB), None);
        assert_eq!(shortfall(10 * GIB, 12 * GIB), None);
        assert_eq!(shortfall(10 * GIB, 11 * GIB - 1), Some(1));
        // Needs 31 GiB, has 24: 8 GiB to free including the 1 GiB margin.
        assert_eq!(shortfall(31 * GIB, 24 * GIB), Some(8 * GIB));
        assert_eq!(shortfall(u64::MAX, 0), Some(u64::MAX));
    }

    #[test]
    fn insufficient_space_reports_the_numbers() {
        let err = check_before_start(31 * GIB, &Ok(24 * GIB), false).unwrap_err();
        assert_eq!(
            err,
            NotEnoughSpace {
                needed: 31 * GIB,
                free: 24 * GIB,
                missing: 8 * GIB
            }
        );
    }

    #[test]
    fn enough_space_ignore_and_unknown_pass() {
        assert!(check_before_start(5 * GIB, &Ok(50 * GIB), false).is_ok());
        assert!(check_before_start(31 * GIB, &Ok(GIB), true).is_ok());
        assert!(check_before_start(0, &Ok(0), false).is_ok());
        let unknown = Err(io::Error::other("no such volume"));
        assert!(check_before_start(31 * GIB, &unknown, false).is_ok());
    }

    #[test]
    fn waiting_resumes_when_everything_fits() {
        // Not much was freed (less than a step), but what is left to download fits now.
        let w = DiskWait::new(2 * GIB, 2 * GIB + 512 * 1024 * 1024);
        assert!(!w.ready(2 * GIB + 512 * 1024 * 1024));
        // 2 GiB + 1 GiB margin needed.
        assert!(!w.ready(3 * GIB - 1));
        assert!(w.ready(3 * GIB));
        // Far from fitting and little freed: keep waiting.
        let w = DiskWait::new(5 * GIB, 10 * 1024 * 1024);
        assert!(!w.ready(10 * 1024 * 1024));
        assert!(!w.ready(512 * 1024 * 1024));
    }

    #[test]
    fn waiting_resumes_on_enough_progress_room() {
        let w = DiskWait::new(100 * GIB, 10 * 1024 * 1024);
        assert!(!w.ready(GIB));
        assert!(w.ready(GIB + 10 * 1024 * 1024));
        assert!(w.ready(8 * GIB));
    }

    #[test]
    fn free_space_that_never_grew_does_not_retry_by_itself() {
        // The volume claims room (quota, odd filesystem) but refused the write.
        let w = DiskWait::new(GIB, 40 * GIB);
        assert!(!w.ready(40 * GIB));
        assert!(!w.ready(30 * GIB));
        assert!(w.ready(40 * GIB + 1));
    }
}
