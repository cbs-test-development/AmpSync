<script lang="ts">
  // The question an AI-started download asks before it begins (D31): one prompt at a time, oldest
  // first. Escape closes it without deciding; the download stays in the queue as "needs approval"
  // with a Review button.
  import { app } from "../core/store.svelte";
  import { approvalFacts, approvalTitle, othersWaiting, visibleApproval } from "../core/aiclients";

  const req = $derived(visibleApproval(app.approvals, app.approvalsDismissed));
  const more = $derived(othersWaiting(app.approvals, app.approvalsDismissed));
  let busy = $state(false);
  let dlg = $state<HTMLDivElement>();

  // Move focus into the dialog (not onto a button: Enter must not allow by accident).
  $effect(() => {
    if (req) dlg?.focus();
  });

  $effect(() => {
    if (!req) return;
    const id = req.id;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !busy) app.dismissApproval(id);
    };
    addEventListener("keydown", onKey);
    return () => removeEventListener("keydown", onKey);
  });

  async function answer(a: "allow" | "always" | "deny") {
    if (!req || busy) return;
    busy = true;
    try {
      await app.answerApproval(req, a);
    } finally {
      busy = false;
    }
  }
</script>

{#if req}
  <div class="scrim">
    <div class="dlg" role="dialog" aria-modal="true" aria-labelledby="ap-title" tabindex="-1" bind:this={dlg}>
      <h3 id="ap-title">{approvalTitle(req.client)}</h3>
      <p>Check the details. You can change your mind later by cancelling it in the queue.</p>
      <dl class="facts">
        {#each approvalFacts(req) as [label, value]}
          <dt>{label}</dt><dd>{value}</dd>
        {/each}
      </dl>
      {#if more > 0}<p class="more">{more} more {more === 1 ? "download is" : "downloads are"} waiting for your answer after this one.</p>{/if}
      <div class="btns">
        <button type="button" class="btn danger" disabled={busy} onclick={() => answer("deny")}>Deny</button>
        <button type="button" class="btn" disabled={busy} onclick={() => answer("always")}>Allow, don't ask again</button>
        <button type="button" class="btn primary" disabled={busy} onclick={() => answer("allow")}>Allow</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .scrim { position: fixed; inset: 0; z-index: 65; background: rgba(6, 8, 11, .62); display: grid; place-items: center; padding: 16px; }
  .dlg {
    width: min(500px, 100%); background: var(--raise); border: 1px solid var(--line); border-top: 2px solid var(--signal);
    border-radius: 4px; padding: 16px 18px 14px; box-shadow: 0 12px 32px rgba(0, 0, 0, .35);
  }
  .dlg:focus { outline: none; }
  h3 { margin: 0 0 6px; font: 600 17px/1.25 var(--f-display); }
  p { margin: 0 0 12px; font-size: 13px; color: var(--muted); }
  .facts { display: grid; grid-template-columns: auto minmax(0, 1fr); gap: 6px 14px; margin: 0 0 14px; font-size: 13px; }
  .facts dt { color: var(--muted); }
  .facts dd { margin: 0; font-family: var(--f-mono); font-size: 12px; overflow-wrap: anywhere; }
  .more { margin: -4px 0 12px; font-size: 12px; }
  .btns { display: flex; justify-content: flex-end; gap: 10px; flex-wrap: wrap; }
</style>
