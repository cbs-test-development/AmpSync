//! Tauri glue for the "AI tools" card (D30): which assistants are installed and connected,
//! connecting and disconnecting them, and the AI-related settings (allowed folders, the
//! ask-before-download switch). The registration logic itself is `ampsync_core::ai_clients`.
//!
//! Connecting the first assistant switches `mcp_enabled` on and opens the bridge; disconnecting
//! the last one switches it off and closes the bridge again.

use std::path::PathBuf;

use ampsync_core::ai_clients::{self, Client, ClientStatus, Env, SystemRunner};
use ampsync_core::settings::Settings;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State};

use crate::AppState;
use crate::error::{CmdError, CmdResult};

fn env() -> CmdResult<Env> {
    ai_clients::registered_exe()
        .and_then(Env::from_system)
        .ok_or_else(|| {
            CmdError::new(
                "error",
                "AmpSync could not find its own location or your home folder.",
            )
        })
}

fn client_of(id: &str) -> CmdResult<Client> {
    Client::from_id(id).ok_or_else(|| CmdError::new("error", "Unknown AI tool."))
}

/// Run blocking work (file reads, a client's CLI) off the async runtime.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| CmdError::new("error", e.to_string()))
}

fn update_settings(state: &AppState, f: impl FnOnce(&mut Settings)) -> CmdResult<Settings> {
    let mut s = state.settings();
    f(&mut s);
    s.save()?;
    *state.settings.write().unwrap_or_else(|p| p.into_inner()) = s.clone();
    Ok(s)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn ai_clients_status() -> CmdResult<Vec<ClientStatus>> {
    let env = env()?;
    blocking(move || ai_clients::status_all(&env)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn ai_client_connect(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> CmdResult<ClientStatus> {
    let client = client_of(&id)?;
    let env = env()?;
    let status = blocking(move || ai_clients::connect(&env, &SystemRunner, client))
        .await?
        .map_err(|e| CmdError::new("error", e))?;
    // The first connected assistant switches AI tools on.
    if !state.settings().mcp_enabled {
        update_settings(&state, |s| s.mcp_enabled = true)?;
    }
    crate::mcp_bridge::start(&app);
    Ok(status)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn ai_client_disconnect(state: State<'_, AppState>, id: String) -> CmdResult<ClientStatus> {
    let client = client_of(&id)?;
    let env = env()?;
    let (status, any_left) = blocking(move || {
        let status = ai_clients::disconnect(&env, &SystemRunner, client)?;
        let any_left = ai_clients::status_all(&env)
            .iter()
            .any(|s| s.status == ai_clients::Status::Connected);
        Ok::<_, String>((status, any_left))
    })
    .await?
    .map_err(|e| CmdError::new("error", e))?;
    // The last one gone: nothing may reach the bridge any more.
    if !any_left {
        if state.settings().mcp_enabled {
            update_settings(&state, |s| s.mcp_enabled = false)?;
        }
        crate::mcp_bridge::stop();
    }
    Ok(status)
}

/// The AI-related settings as the card shows them.
#[derive(Serialize)]
pub struct AiSettings {
    /// What the user chose; empty means the default applies.
    pub allowed_roots: Vec<PathBuf>,
    /// The folders in force (the choice, else the default folder, else Downloads/AmpSync).
    pub effective_roots: Vec<PathBuf>,
    pub confirm: bool,
    /// AI tools may save to any folder except system folders.
    pub allow_anywhere: bool,
}

fn ai_settings_of(s: &Settings) -> AiSettings {
    AiSettings {
        allowed_roots: s.mcp_allowed_roots.clone(),
        effective_roots: s.mcp_roots(),
        confirm: s.mcp_confirm_downloads,
        allow_anywhere: s.mcp_allow_anywhere,
    }
}

#[tauri::command(rename_all = "snake_case")]
pub fn ai_settings_get(state: State<'_, AppState>) -> AiSettings {
    ai_settings_of(&state.settings())
}

#[derive(Deserialize)]
pub struct AiSettingsPatch {
    pub allowed_roots: Option<Vec<PathBuf>>,
    pub confirm: Option<bool>,
    pub allow_anywhere: Option<bool>,
}

/// Roots must be absolute and existing folders; duplicates are dropped.
pub fn clean_roots(roots: Vec<PathBuf>) -> Result<Vec<PathBuf>, String> {
    let mut out: Vec<PathBuf> = Vec::new();
    for r in roots {
        if !r.is_absolute() {
            return Err(format!("{} is not a full folder path.", r.display()));
        }
        if !r.is_dir() {
            return Err(format!("{} is not an existing folder.", r.display()));
        }
        let key = |p: &PathBuf| {
            let s = p.to_string_lossy().trim_end_matches(['\\', '/']).to_string();
            if cfg!(windows) { s.to_lowercase() } else { s }
        };
        if !out.iter().any(|o| key(o) == key(&r)) {
            out.push(r);
        }
    }
    Ok(out)
}

#[tauri::command(rename_all = "snake_case")]
pub fn ai_settings_set(state: State<'_, AppState>, patch: AiSettingsPatch) -> CmdResult<AiSettings> {
    let roots = patch
        .allowed_roots
        .map(clean_roots)
        .transpose()
        .map_err(|e| CmdError::new("error", e))?;
    let s = update_settings(&state, |s| {
        if let Some(r) = roots {
            s.mcp_allowed_roots = r;
        }
        if let Some(c) = patch.confirm {
            s.mcp_confirm_downloads = c;
        }
        if let Some(a) = patch.allow_anywhere {
            s.mcp_allow_anywhere = a;
        }
    })?;
    Ok(ai_settings_of(&s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_must_be_absolute_existing_folders_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().to_path_buf();
        let with_slash = PathBuf::from(format!("{}/", a.display()));
        assert_eq!(clean_roots(vec![a.clone(), with_slash]).unwrap(), vec![a.clone()]);
        assert!(clean_roots(vec![PathBuf::from("relative/dir")]).is_err());
        assert!(clean_roots(vec![dir.path().join("missing")]).is_err());
        let file = dir.path().join("f.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(clean_roots(vec![file]).is_err());
        assert!(clean_roots(vec![]).unwrap().is_empty());
    }
}
