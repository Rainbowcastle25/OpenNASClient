<script lang="ts">
  import { tick } from 'svelte';
  import { api, type LinkSummary, type PairedSummary } from './api';

  let { busy = $bindable(false), connect, open, manual }: {
    busy: boolean;
    connect: (endpoint: string) => Promise<void>;
    open: () => void;
    manual?: () => void;
  } = $props();

  const icons = {
    alert: 'M12 3 2 21h20L12 3Z M12 9v4 M12 17h.01',
    check: 'm5 12 4 4L19 6',
    folder: 'M3 7V5h7l2 2h9v13H3Z',
    link: 'M10 14a4 4 0 0 0 5.7 0L19 10.7a4 4 0 0 0-5.7-5.7L12 6.3 M14 10a4 4 0 0 0-5.7 0L5 13.3a4 4 0 0 0 5.7 5.7L12 17.7',
    paste: 'M9 4H15V7H9Z M9 5H5V21H19V5H15',
    refresh: 'M20 7v5h-5 M4 17v-5h5 M5.1 8a8 8 0 0 1 13.2-2l1.7 2 M4 16l1.7 2A8 8 0 0 0 18.9 16',
    server: 'M3 4H21V10H3Z M3 14H21V20H3Z M7 7H7.01 M7 17H7.01',
    shield: 'M12 3L20 6V12C20 17 16 20 12 21C8 20 4 17 4 12V6Z M9 12L11 14L15 10',
    x: 'M6 6L18 18 M18 6L6 18',
  };
  type Issue = { kind: string; message: string };

  let summary = $state<LinkSummary>();
  let paired = $state<PairedSummary>();
  let issue = $state<Issue>();
  let progress = $state('');
  let linked = $state(false);
  let pasteField = $state<HTMLInputElement>();
  let linkButton = $state<HTMLButtonElement>();
  let openButton = $state<HTMLButtonElement>();
  let compatibility = $derived(paired?.compatibility ?? summary?.compatibility);
  let update = $derived(
    compatibility?.status === 'update_companion' ? 'Update the OpenNAS app on your NAS' :
    compatibility?.status === 'update_client' ? 'Update this app' : ''
  );

  function pairingIssue(reason: unknown): Issue {
    if (reason && typeof reason === 'object' && 'kind' in reason && typeof reason.kind === 'string') {
      const message = 'message' in reason && typeof reason.message === 'string' ? reason.message : '';
      return { kind: reason.kind, message };
    }
    return {
      kind: 'message',
      message: typeof reason === 'string' ? reason : 'OpenNAS could not complete pairing.',
    };
  }

  async function inspect() {
    if (busy) return;
    busy = true;
    issue = undefined;
    progress = 'Checking link…';
    try {
      summary = await api.inspectPairingLink();
    } catch (reason) {
      issue = pairingIssue(reason);
    } finally {
      busy = false;
      progress = '';
      await tick();
      if (summary) linkButton?.focus();
      else pasteField?.focus();
    }
  }

  async function clear() {
    summary = undefined;
    issue = undefined;
    await tick();
    pasteField?.focus();
  }

  async function linkNas() {
    if (busy) return;
    busy = true;
    issue = undefined;
    try {
      if (!paired) {
        progress = 'Linking NAS…';
        paired = await api.pairWithLink();
      }
      progress = 'Connecting…';
      await connect(paired.endpoint);
      linked = true;
    } catch (reason) {
      const failure = pairingIssue(reason);
      if (failure.kind !== 'cancelled') {
        issue = failure;
        if (!paired) summary = undefined;
      }
    } finally {
      busy = false;
      progress = '';
      await tick();
      if (linked) openButton?.focus();
      else if (summary) linkButton?.focus();
      else pasteField?.focus();
    }
  }
</script>

{#snippet icon(name: keyof typeof icons, style = '')}
  <svg class="pair-icon {style}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
    <path d={icons[name]} />
  </svg>
{/snippet}

<section class="add-nas" aria-label="NAS pairing">
  {#if summary}
    <dl class="pair-summary">
      <dt aria-label="NAS">{@render icon('server')}</dt>
      <dd class="pair-name"><bdi>{paired?.name ?? summary.name}</bdi></dd>
      <dt aria-label="Address">{@render icon('link')}</dt>
      <dd class="pair-number" dir="ltr">{summary.host}</dd>
      <dt aria-label="Certificate prefix">{@render icon('shield')}</dt>
      <dd class="pair-number" dir="ltr">{summary.fingerprint_prefix}</dd>
      <dt aria-label="NAS app version">{@render icon(update ? 'alert' : 'check', update ? '' : 'pair-ok')}</dt>
      <dd class="pair-number">v{compatibility?.companion_version}{#if compatibility?.status === 'update_companion'} &lt; {compatibility.minimum_version}{/if}</dd>
    </dl>

    {#if linked}
      <div class="row pair-row">
        {@render icon('check', 'pair-ok')}
        <strong class="pair-grow"><bdi>{paired?.name}</bdi></strong>
        <button class="button primary pair-button" bind:this={openButton} onclick={open}>
          {@render icon('folder')} Open
        </button>
      </div>
    {:else}
      <div class="actions pair-actions">
        {#if !update || paired}
          <button class="button primary pair-button" bind:this={linkButton} onclick={linkNas} disabled={busy}>
            {@render icon('link')} {paired ? 'Retry connection' : 'Link'}
          </button>
        {/if}
        {#if !paired}
          <button class="button pair-button" aria-label="Cancel" title="Cancel" onclick={clear} disabled={busy}>
            {@render icon('x')}
          </button>
        {/if}
      </div>
    {/if}
  {:else}
    <div class="pair-paste">
      <input readonly bind:this={pasteField} aria-label="Pairing link" placeholder="opennas://pair/v1#…"
        disabled={busy}
        onkeydown={(event) => {
          if (((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'v') || (event.shiftKey && event.key === 'Insert')) {
            event.preventDefault();
            void inspect();
          }
        }}>
      <button class="button primary pair-button" aria-label="Paste link" title="Paste link" onclick={inspect} disabled={busy}>
        {@render icon('paste')}
      </button>
    </div>
    {#if !progress && manual}
      <div class="row pair-row pair-other">
        {@render icon('server')}
        <span class="pair-grow">Other WebDAV</span>
        <button class="button pair-button" aria-label="Connect manually" title="Connect manually" onclick={manual} disabled={busy}>
          {@render icon('refresh')}
        </button>
      </div>
    {/if}
  {/if}

  {#if progress}
    <p class="pair-notice" role="status">{progress}</p>
  {/if}
  {#if update}
    <p class="pair-notice" role="status">{@render icon('refresh')} {update}</p>
  {/if}
  {#if issue}
    <p class="pair-notice pair-error" role="alert">
      {@render icon(issue.kind === 'certificate' ? 'shield' : 'alert')}
      {issue.message}
    </p>
  {/if}
</section>
