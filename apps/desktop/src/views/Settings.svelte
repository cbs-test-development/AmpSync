<script lang="ts">
  import { open as openDialog } from "@tauri-apps/plugin-dialog";
  import { app, type Theme } from "../core/store.svelte";
  import { api, toCmdError } from "../core/api";
  import { browserName } from "../core/signin";
  import type { CloseBehavior, SplashMode } from "../core/types";
  import {
    buttonsFor,
    connectedMessage,
    rootsHint,
    rootsText,
    anywhereWarning,
    rowText,
    showsCommand,
    statusLook,
    summary,
    withRoot,
    withoutRoot,
    type ClientAction,
  } from "../core/aiclients";
  import type { AiClientStatus, AiSettings } from "../core/types";

  const MB = 1024 * 1024;
  const caps = [
    { label: "No limit", value: 0 },
    { label: "50 MB/s", value: 50 * MB },
    { label: "20 MB/s", value: 20 * MB },
    { label: "5 MB/s", value: 5 * MB },
    { label: "1 MB/s", value: 1 * MB },
  ];

  const s = $derived(app.settings);
  const capValue = $derived(s?.bandwidth_limit ?? 0);
  const capKnown = $derived(caps.some((c) => c.value === capValue));

  let destDraft = $state("");
  let destDirty = false;
  $effect(() => {
    if (!destDirty) destDraft = s?.default_dest ?? "";
  });

  async function commitDest() {
    destDirty = false;
    const v = destDraft.trim();
    await app.saveSettings({ default_dest: v === "" ? null : v });
  }

  async function browse() {
    try {
      const picked = await openDialog({ directory: true, multiple: false, defaultPath: destDraft || undefined });
      if (typeof picked === "string") {
        destDraft = picked;
        await commitDest();
      }
    } catch (e) {
      app.toast(toCmdError(e).message);
    }
  }

  // "Files at the same time": Auto (AmpSync tunes it) or a fixed number from 1 to 16.
  const parallelValue = $derived(s?.auto_tune === false ? String(s.parallel_files) : "auto");
  function setParallel(v: string) {
    if (v === "auto") void app.saveSettings({ auto_tune: true });
    else void app.saveSettings({ auto_tune: false, parallel_files: Number(v) });
  }

  const splashModes: { id: SplashMode; label: string }[] = [
    { id: "on", label: "On" },
    { id: "reduced", label: "Reduced motion" },
    { id: "off", label: "Off" },
  ];

  const themes: { id: Theme; label: string }[] = [
    { id: "system", label: "System" },
    { id: "dark", label: "Dark" },
    { id: "light", label: "Light" },
  ];

  let confirmRemove = $state(false);
  let removing = $state(false);
  let cancelBtn = $state<HTMLButtonElement>();

  $effect(() => {
    if (!confirmRemove) return;
    cancelBtn?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !removing) confirmRemove = false;
    };
    addEventListener("keydown", onKey);
    return () => removeEventListener("keydown", onKey);
  });

  async function removeAll() {
    removing = true;
    try {
      // On success AmpSync closes, cleans up and opens again by itself.
      await api.purgeEverything();
    } catch (e) {
      removing = false;
      confirmRemove = false;
      app.toast(toCmdError(e).message);
    }
  }

  const link = $derived(app.link);
  const linked = $derived(link?.enabled === true);

  const isWindows = $derived(app.info?.os === "windows");

  // ----- AI tools (D28 to D31) -----
  let aiClients = $state<AiClientStatus[] | null>(null);
  let aiSettings = $state<AiSettings | null>(null);
  let aiBusy = $state<string | null>(null);
  let aiErrors = $state<Record<string, string>>({});

  async function loadAi() {
    try {
      [aiClients, aiSettings] = await Promise.all([api.aiClientsStatus(), api.aiSettingsGet()]);
    } catch (e) {
      app.toast(toCmdError(e).message);
    }
  }

  // The settings page stays mounted while hidden: look again whenever it is opened, since the
  // user may have installed or set up a client in the meantime.
  $effect(() => {
    if (app.view === "settings") void loadAi();
  });

  async function clientAction(c: AiClientStatus, action: ClientAction) {
    aiErrors = { ...aiErrors, [c.id]: "" };
    if (action === "recheck") {
      aiBusy = c.id;
      await loadAi();
      aiBusy = null;
      const now = aiClients?.find((x) => x.id === c.id);
      if (now && now.status === c.status) app.toast(now.manual_command ? "Still can't find claude. Run the command above, then check again." : "Nothing has changed.");
      return;
    }
    aiBusy = c.id;
    try {
      const updated = action === "connect" ? await api.aiClientConnect(c.id) : await api.aiClientDisconnect(c.id);
      app.toast(action === "connect" ? connectedMessage(updated) : `${updated.name} disconnected`);
    } catch (e) {
      aiErrors = { ...aiErrors, [c.id]: toCmdError(e).message };
    } finally {
      aiBusy = null;
      await loadAi();
      // Connecting the first client or disconnecting the last one switches AI tools on or off.
      try {
        app.settings = await api.getSettings();
      } catch {
        /* the card does not depend on it */
      }
    }
  }

  async function copyCommand(c: AiClientStatus) {
    if (!c.manual_command) return;
    try {
      await navigator.clipboard.writeText(c.manual_command);
      app.toast("Command copied");
    } catch {
      const code = document.getElementById(`ai-cmd-${c.id}`);
      if (code) {
        const r = document.createRange();
        r.selectNodeContents(code);
        getSelection()?.removeAllRanges();
        getSelection()?.addRange(r);
      }
      app.toast("Selected. Press Ctrl+C to copy");
    }
  }

  async function setConfirm(on: boolean) {
    try {
      aiSettings = await api.aiSettingsSet({ confirm: on });
      app.settings = await api.getSettings();
    } catch (e) {
      app.toast(toCmdError(e).message);
      await loadAi();
    }
  }

  async function setAnywhere(on: boolean) {
    try {
      aiSettings = await api.aiSettingsSet({ allow_anywhere: on });
      app.settings = await api.getSettings();
    } catch (e) {
      app.toast(toCmdError(e).message);
      await loadAi();
    }
  }

  async function saveRoots(roots: string[]) {
    try {
      aiSettings = await api.aiSettingsSet({ allowed_roots: roots });
      app.settings = await api.getSettings();
    } catch (e) {
      app.toast(toCmdError(e).message);
    }
  }

  async function addRoot() {
    try {
      const start = aiSettings?.allowed_roots[0] ?? aiSettings?.effective_roots[0] ?? s?.default_dest ?? undefined;
      const picked = await openDialog({ directory: true, multiple: false, defaultPath: start });
      if (typeof picked === "string") await saveRoots(withRoot(aiSettings?.allowed_roots ?? [], picked));
    } catch (e) {
      app.toast(toCmdError(e).message);
    }
  }

  const aiRoots = $derived(aiSettings?.allowed_roots ?? []);
  const aiHint = $derived(aiSettings ? rootsHint(aiSettings.allowed_roots, aiSettings.effective_roots, aiSettings.allow_anywhere) : "");
  const aiWarn = $derived(aiSettings ? anywhereWarning(aiSettings.allow_anywhere, aiSettings.confirm) : null);
</script>

{#if s}
  <div class="panel">
    <div class="panel-h"><span class="label">Downloads</span><span class="meta">saved automatically</span></div>
    <div class="form-grid">
      <div>
        <label class="label" for="s-dest">Default folder</label>
        <div class="paste">
          <input class="field" id="s-dest" bind:value={destDraft} oninput={() => (destDirty = true)} onblur={commitDest} onkeydown={(e) => e.key === "Enter" && commitDest()} spellcheck="false" autocomplete="off" placeholder="Ask me each time" />
          <button type="button" class="btn" onclick={browse}>Browse</button>
        </div>
      </div>
      <div>
        <label class="label" for="s-par">Files at the same time</label>
        <select class="field" id="s-par" value={parallelValue} onchange={(e) => setParallel(e.currentTarget.value)}>
          <option value="auto">Auto (recommended)</option>
          {#each Array.from({ length: 16 }, (_, i) => i + 1) as n}<option value={String(n)}>{n}</option>{/each}
        </select>
        <p class="hint">{s.auto_tune ? "AmpSync adds downloads while your connection keeps up and backs off when SharePoint asks it to slow down." : "Always this many, whatever the connection does."} Applies to the next download that starts.</p>
      </div>
      <div>
        <label class="label" for="s-cap">Speed limit</label>
        <select class="field" id="s-cap" value={String(capValue)} onchange={(e) => app.saveSettings({ bandwidth_limit: Number(e.currentTarget.value) || null })}>
          {#each caps as c}<option value={String(c.value)}>{c.label}</option>{/each}
          {#if !capKnown}<option value={String(capValue)}>{(capValue / MB).toFixed(1)} MB/s</option>{/if}
        </select>
      </div>
      <div>
        <span class="label" id="close-label">When the window closes</span>
        <div class="radio-row" style="padding-top: 6px" role="radiogroup" aria-labelledby="close-label">
          {#each [["ask", "Ask"], ["tray", "Keep going in tray"], ["pause", "Pause"]] as [v, text]}
            <label><input type="radio" name="close" value={v} checked={s.close_behavior === v} onchange={() => app.saveSettings({ close_behavior: v as CloseBehavior })} /> {text}</label>
          {/each}
        </div>
      </div>
    </div>
  </div>

  <div class="panel signing">
    <div class="panel-h"><span class="label">Signing in</span></div>
    <div class="toggle">
      <div>
        <strong>Browser link</strong><span class="new">new</span>
        <p>Reuse the SharePoint sign-in from Edge or Chrome so AmpSync never shows a sign-in window. Needs the AmpSync extension in your browser.</p>
      </div>
      <span class="act">
        {#if linked}
          <span class="state {link?.connected ? 's-ok' : 's-wait'}">{link?.connected ? `linked · ${browserName(link.browser)}` : "linked · not connected"}</span>
          <button type="button" class="btn ghost" onclick={() => app.go("signins")}>Manage</button>
        {:else}
          <span class="state s-skip">not set up</span>
          <button type="button" class="btn primary" onclick={() => app.openGuide()}>Set up (2 min)</button>
        {/if}
      </span>
    </div>
    <div class="toggle">
      <div><strong>Keep sign-ins fresh in the background</strong><p>While a download runs, AmpSync renews the sign-in through the browser link a little before it expires, so the download never pauses.</p></div>
      <span class="switch"><input type="checkbox" aria-label="Keep sign-ins fresh in the background" checked={linked && s.renew_in_background} disabled={!linked} onchange={(e) => app.saveSettings({ renew_in_background: e.currentTarget.checked })} /><i></i></span>
    </div>
    <div class="toggle">
      <div><strong>Use my Windows work account</strong><p>{isWindows ? "Signs in with the account you use to log in to Windows when your company allows it, so there's often no prompt. Takes effect the next time AmpSync starts." : "Windows only."}</p></div>
      <span class="switch"><input type="checkbox" aria-label="Use my Windows work account" checked={s.use_windows_account} disabled={!isWindows} onchange={(e) => app.saveSettings({ use_windows_account: e.currentTarget.checked })} /><i></i></span>
    </div>
    <div class="toggle">
      <div><strong>Remember passwords in the sign-in window</strong><p>Off by default. Only affects AmpSync's own sign-in window, never your browsers.</p></div>
      <span class="switch"><input type="checkbox" aria-label="Remember passwords in the sign-in window" checked={s.save_passwords} onchange={(e) => app.saveSettings({ save_passwords: e.currentTarget.checked })} /><i></i></span>
    </div>
  </div>

  <div class="panel ai">
    <div class="panel-h"><span class="label">AI tools<span class="new">new</span></span><span class="meta">{summary(aiClients)}</span></div>
    <div class="intro">Let <strong>Claude</strong> and <strong>Codex</strong> on this computer list SharePoint folders and start downloads through AmpSync. Everything runs here: the AI app starts AmpSync on your machine, and downloads appear in your queue like any other.</div>
    {#if aiClients}
      {#each aiClients as c (c.id)}
        {@const look = statusLook(c.status)}
        <div class="toggle">
          <div>
            <strong>{c.name}</strong>
            <p>{rowText(c)}</p>
            {#if showsCommand(c)}
              <div class="cmd"><code id="ai-cmd-{c.id}">{c.manual_command}</code><button type="button" class="btn" onclick={() => copyCommand(c)}>Copy</button></div>
            {:else if c.status === "needs_repair" && c.detail}
              <p class="path">{c.detail}</p>
            {/if}
            {#if aiErrors[c.id]}<p class="err" role="alert">{aiErrors[c.id]}</p>{/if}
          </div>
          <span class="act">
            <span class="state {look.cls}">{aiBusy === c.id ? "working…" : look.text}</span>
            {#each buttonsFor(c) as b}
              <button type="button" class="btn {b.look === 'plain' ? '' : b.look}" disabled={aiBusy !== null} onclick={() => clientAction(c, b.action)}>{b.label}</button>
            {/each}
          </span>
        </div>
      {/each}
    {:else}
      <div class="toggle"><p>Looking for Claude Code, Codex and Claude Desktop…</p></div>
    {/if}

    <div class="toggle">
      <div>
        <strong>Ask before AI downloads start</strong>
        <p>AmpSync opens and shows what the AI wants to download, how big it is and where it goes. Nothing starts until you choose Allow.</p>
      </div>
      <span class="switch"><input type="checkbox" aria-label="Ask before AI downloads start" checked={aiSettings?.confirm ?? true} disabled={!aiSettings} onchange={(e) => setConfirm(e.currentTarget.checked)} /><i></i></span>
    </div>

    <div class="toggle">
      <div>
        <strong>Let AI tools save anywhere</strong>
        <p>Off: only the folders below. On: any folder on this computer except system folders. AmpSync still never deletes files, and the approval prompt still applies when it is on.</p>
        {#if aiWarn}<p class="s-bad">{aiWarn}</p>{/if}
      </div>
      <span class="switch"><input type="checkbox" aria-label="Let AI tools save anywhere" checked={aiSettings?.allow_anywhere ?? false} disabled={!aiSettings} onchange={(e) => setAnywhere(e.currentTarget.checked)} /><i></i></span>
    </div>

    <div class="toggle">
      <div>
        <strong>Folders AI tools may save to</strong>
        <p>{rootsText(aiSettings?.allow_anywhere ?? false)}</p>
        <div class="roots">
          {#each aiRoots as r, i}
            <div class="root"><span>{r}</span><button type="button" class="x" aria-label="Remove {r}" onclick={() => saveRoots(withoutRoot(aiRoots, i))}>Remove</button></div>
          {/each}
          {#if aiHint}<p class="hint">{aiHint}</p>{/if}
        </div>
      </div>
      <span class="act"><button type="button" class="btn" disabled={!aiSettings} onclick={addRoot}>Add folder</button></span>
    </div>

    <div class="note">
      What the AI app sees: folder and file names, sizes and download progress. It never sees your sign-in. AmpSync stays download-only: AI tools cannot delete files on SharePoint or on this computer.
    </div>
  </div>

  <div class="panel">
    <div class="toggle">
      <div><strong>Notify when downloads finish</strong><p>A notification when a download finishes, stops with an error, or needs you to sign in, shown only while AmpSync's window is in the background.</p></div>
      <span class="switch"><input type="checkbox" aria-label="Notify when downloads finish" checked={s.notify_on_finish === true} onchange={(e) => app.saveSettings({ notify_on_finish: e.currentTarget.checked })} /><i></i></span>
    </div>
    <div class="toggle">
      <div><strong>Check for new versions</strong><p>Looks at GitHub Releases once a day. Nothing else is sent, and nothing is installed without you.</p></div>
      <span class="switch"><input type="checkbox" aria-label="Check for new versions" checked={s.check_updates} onchange={(e) => app.saveSettings({ check_updates: e.currentTarget.checked })} /><i></i></span>
    </div>
    <div class="toggle">
      <div><strong>Walkthrough</strong><p>The short tour shown the first time AmpSync opens, including browser link set-up.</p></div>
      <button type="button" class="btn" id="replay" onclick={() => app.startTour()}>Show again</button>
    </div>
  </div>

  <div class="panel">
    <div class="toggle">
      <div><strong>Appearance</strong><p>Follow the system, or pick a theme.</p></div>
      <div class="theme-switch" role="group" aria-label="Theme">
        {#each themes as t}
          <button type="button" aria-pressed={app.theme === t.id} onclick={() => app.setTheme(t.id)}>{t.label}</button>
        {/each}
      </div>
    </div>
    <div class="toggle">
      <div><strong>Startup animation</strong><p>The short animation when AmpSync opens. Reduced motion shows a still logo and fades out; Off goes straight to the app. A click or any key skips it, and your system's reduce-motion setting is respected.</p></div>
      <div class="theme-switch" role="group" aria-label="Startup animation">
        {#each splashModes as m}
          <button type="button" aria-pressed={s.splash === m.id} onclick={() => app.saveSettings({ splash: m.id })}>{m.label}</button>
        {/each}
      </div>
    </div>
  </div>

  <div class="panel danger-zone">
    <div class="toggle">
      <div><strong>Remove all AmpSync data</strong><p>Signs you out everywhere and deletes your settings, saved sign-ins and download history from this computer. Your downloaded files are not touched. AmpSync then restarts as if it was just installed.</p></div>
      <button type="button" class="btn danger" id="remove-all" onclick={() => (confirmRemove = true)}>Remove all data</button>
    </div>
  </div>

  {#if confirmRemove}
    <div class="scrim">
      <div class="dlg" role="alertdialog" aria-modal="true" aria-labelledby="rm-title" aria-describedby="rm-body">
        <h3 id="rm-title">Remove all AmpSync data?</h3>
        <p id="rm-body">This signs you out of every SharePoint site and deletes your settings, queue and download history. AmpSync closes and opens again from scratch. Files you already downloaded stay where they are. This cannot be undone.</p>
        <div class="row">
          <button type="button" class="btn ghost" bind:this={cancelBtn} disabled={removing} onclick={() => (confirmRemove = false)}>Cancel</button>
          <button type="button" class="btn danger" disabled={removing} onclick={removeAll}>{removing ? "Removing…" : "Remove everything"}</button>
        </div>
      </div>
    </div>
  {/if}
{/if}

<style>
  .signing { border-color: var(--signal); }
  .ai { border-color: var(--signal); }
  .intro { padding: 12px 14px; border-bottom: 1px solid var(--line); font-size: 13px; color: var(--muted); max-width: 78ch; }
  .intro strong { color: var(--fg); font-weight: 500; }
  .cmd { margin-top: 8px; display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 8px; align-items: center; }
  .cmd code { display: block; font: 12px var(--f-mono); background: var(--panel); border: 1px solid var(--line); border-radius: 4px; padding: 7px 10px; overflow-x: auto; white-space: nowrap; }
  .path { font: 12px var(--f-mono); color: var(--muted); overflow-wrap: anywhere; }
  .err { color: var(--crit); }
  .roots { display: grid; gap: 6px; margin-top: 8px; }
  .root { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 8px; align-items: center; background: var(--panel); border: 1px solid var(--line); border-radius: 4px; padding: 5px 6px 5px 10px; }
  .root span { font: 12px var(--f-mono); overflow-wrap: anywhere; }
  .root .x { background: none; border: 0; color: var(--muted); cursor: pointer; padding: 2px 6px; font-size: 13px; }
  .root .x:hover { color: var(--crit); }
  .note { padding: 10px 14px; font-size: 12px; color: var(--muted); background: var(--panel); border-top: 1px solid var(--line); }
  .act { display: flex; gap: 12px; align-items: center; flex: none; }
  .new {
    font: 600 10px/1 var(--f-display); letter-spacing: .08em; text-transform: uppercase; color: var(--signal-ink);
    background: var(--signal); border-radius: 2px; padding: 3px 5px; margin-left: 8px; vertical-align: 2px;
  }
  .danger-zone { border-color: var(--crit); }
  .scrim { position: fixed; inset: 0; z-index: 60; background: rgba(6, 8, 11, .62); display: grid; place-items: center; padding: 16px; }
  .dlg {
    width: min(460px, 100%); background: var(--raise); border: 1px solid var(--line); border-top: 2px solid var(--crit);
    border-radius: 4px; padding: 16px 18px 14px; box-shadow: 0 12px 32px rgba(0, 0, 0, .35);
  }
  .dlg h3 { margin: 0 0 6px; font: 600 17px/1.25 var(--f-display); }
  .dlg p { margin: 0 0 14px; font-size: 13px; color: var(--muted); }
  .dlg .row { display: flex; justify-content: space-between; align-items: center; gap: 10px; flex-wrap: wrap; }
  .toggle { display: flex; align-items: center; justify-content: space-between; gap: 16px; padding: 12px 14px; border-bottom: 1px solid var(--line); }
  .toggle:last-child { border-bottom: 0; }
  .toggle p { margin: 2px 0 0; font-size: 12px; color: var(--muted); max-width: 70ch; }
  .switch { position: relative; width: 36px; height: 20px; flex: none; }
  .switch input { position: absolute; opacity: 0; inset: 0; margin: 0; cursor: pointer; }
  .switch input:disabled { cursor: default; }
  .switch i { position: absolute; inset: 0; background: var(--grid); border: 1px solid var(--line); border-radius: 10px; pointer-events: none; }
  .switch i::after { content: ""; position: absolute; top: 2px; left: 2px; width: 14px; height: 14px; border-radius: 50%; background: var(--muted); transition: transform .15s; }
  .switch input:checked + i { background: var(--signal); border-color: var(--signal); }
  .switch input:checked + i::after { transform: translateX(16px); background: var(--signal-ink); }
  .switch input:focus-visible + i { outline: 2px solid var(--signal); outline-offset: 2px; }
  .switch input:disabled + i { opacity: .5; }
  .theme-switch { display: flex; border: 1px solid var(--line); border-radius: 4px; overflow: hidden; flex: none; }
  .theme-switch button { background: none; border: 0; padding: 4px 12px; cursor: pointer; font-size: 12px; color: var(--muted); }
  .theme-switch button[aria-pressed="true"] { background: var(--raise); color: var(--fg); }
  @media (prefers-reduced-motion: reduce) {
    .switch i::after { transition: none; }
  }
</style>
