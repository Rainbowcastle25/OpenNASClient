<script lang="ts">
  import { onDestroy, onMount, tick } from 'svelte';
  import privacyPolicy from '../../../PRIVACY.md?raw';
  import AddNas from './AddNas.svelte';
  import androidLogo from '../src-tauri/gen/android/app/src/main/res/mipmap-xhdpi/ic_launcher.png';
  import { api, type Connection, type Entry, type Listing, type Status, type VerifiedFile } from './api';

  const library = [
    { id: 'overview', label: 'Overview' },
    { id: 'files', label: 'Files' },
    { id: 'photos', label: 'Photos' },
    { id: 'music', label: 'Music' },
    { id: 'recycle', label: 'Recycle Bin' },
  ] as const;
  const management = [
    { id: 'backup', label: 'Backup & Restore' },
    { id: 'tasks', label: 'Task Manager' },
    { id: 'storage', label: 'Storage' },
    { id: 'apps', label: 'App Center' },
    { id: 'control', label: 'Settings' },
  ] as const;
  type View = (typeof library | typeof management)[number]['id'] | 'notifications' | 'add' | 'manual';
  const allPages = [...library, ...management, { id: 'notifications', label: 'Notifications' } as const];
  const pageSize = 100;
  // A phone can't draw tens of thousands of rows at once.
  const rowStep = 500;
  const images = /\.(jpe?g|png|heic|gif|webp|avif|tiff?)$/i;
  const videos = /\.(mp4|m4v|mov|mkv|webm|avi)$/i;
  const audio = /\.(mp3|m4a|wav|flac|ogg|aac)$/i;
  const previewable = /\.(jpe?g|png)$/i;
  const android = /\bAndroid\b/.test(navigator.userAgent);
  const privacyParagraphs = privacyPolicy.trim().split(/\r?\n\r?\n/).slice(1);

  let current = $state<View>('add');
  let endpoint = $state('');
  let host = $state('');
  let pinned = $state(false);
  let search = $state('');
  let notice = $state('');
  let error = $state('');
  let busy = $state(false);
  let pairingBusy = $state(false);
  let reconnecting = $state(false);
  let running = $state(false);
  let stopping = $state(false);
  let loading = $state(false);
  let location = $state<Entry[]>([]);
  let listing = $state<Listing | null>(null);
  let rows = $state(rowStep);
  let selected = $state<Entry | null>(null);
  let preview = $state('');
  let previewError = $state('');
  let inspector = $state<HTMLElement>();
  let downloading = $state(false);
  let downloadNote = $state('');
  let downloadFailed = $state(false);
  let status = $state<Status | null>(null);
  let verified = $state<VerifiedFile[]>([]);
  let offset = $state(0);
  let browseVersion = 0;
  let previewVersion = 0;
  let statusVersion = 0;
  let recordsVersion = 0;
  let verifiedCount = $derived(status?.verified ?? 0);
  let verifiedLabel = $derived(`${verifiedCount} file${verifiedCount === 1 ? '' : 's'} verified`);
  let alertCount = $derived((status?.alerts ?? 0) + (status?.pausedReason ? 1 : 0));
  let title = $derived(current === 'add' ? 'Add NAS' : current === 'manual' ? 'Other WebDAV' :
    allPages.find(page => page.id === current)?.label ?? 'Files');
  let query = $derived(search.trim().toLocaleLowerCase());
  let entries = $derived(listing?.entries ?? []);
  let matchingPages = $derived(allPages.filter(page => query && page.label.toLocaleLowerCase().includes(query)));
  let visibleEntries = $derived(entries.filter(entry => {
    if (query) return entry.name.toLocaleLowerCase().includes(query);
    if (entry.directory) return true;
    if (current === 'photos') return images.test(entry.name) || videos.test(entry.name);
    if (current === 'music') return audio.test(entry.name);
    return true;
  }));

  // A new folder, search or filter starts from the top again.
  $effect.pre(() => {
    void visibleEntries;
    rows = rowStep;
  });

  const dateFormat = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });
  const quantity = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
  const date = (seconds: number | null) => seconds === null ? '—' : dateFormat.format(seconds * 1000);
  function size(bytes: number | null) {
    if (bytes === null) return '—';
    let amount = bytes;
    for (const unit of ['B', 'KiB', 'MiB', 'GiB', 'TiB']) {
      if (amount < 1024 || unit === 'TiB') return `${quantity.format(amount)} ${unit}`;
      amount /= 1024;
    }
    return '—';
  }

  const files = (count: number) => `${count} file${count === 1 ? '' : 's'}`;
  const notBackedUp = (count: number) => `${files(count)} ${count === 1 ? 'was' : 'were'} not backed up.`;

  function message(reason: unknown) {
    return typeof reason === 'string' ? reason : 'OpenNAS could not complete this request.';
  }

  function resetPreview() {
    if (preview) URL.revokeObjectURL(preview);
    preview = '';
    previewError = '';
    return ++previewVersion;
  }

  function clearSelection() {
    if (!selected) return;
    selected = null;
    downloadNote = '';
    if (downloading) cancelDownload();
    // The cancellation only invalidates older Rust requests.
    void api.preview(null, resetPreview()).catch(() => {});
  }

  onDestroy(clearSelection);

  async function loadFolder(next: Entry[]) {
    const version = ++browseVersion;
    clearSelection();
    loading = true;
    error = '';
    try {
      const result = await api.browse(next.at(-1)?.href ?? null);
      if (version !== browseVersion) return;
      listing = result;
      location = next;
      clearSelection();
    } catch (reason) {
      if (version === browseVersion) error = message(reason);
    } finally {
      if (version === browseVersion) loading = false;
    }
  }

  async function refreshStatus() {
    const version = ++statusVersion;
    try {
      const result = await api.status();
      if (version === statusVersion) status = result;
    } catch (reason) {
      if (version === statusVersion) error = message(reason);
    }
  }

  async function loadVerified(nextOffset: number) {
    const version = ++recordsVersion;
    try {
      const result = await api.verified(nextOffset);
      if (version !== recordsVersion) return;
      verified = result;
      offset = nextOffset;
    } catch (reason) {
      if (version === recordsVersion) error = message(reason);
    }
  }

  function canNavigate(view: View) {
    return !pairingBusy || (android && reconnecting && view === 'control');
  }

  function navigate(view: View) {
    if (!canNavigate(view)) return;
    search = '';
    error = '';
    if (current !== view) clearSelection();
    current = view;
    if (!host) return;
    if (view === 'backup') void loadVerified(0);
    if (view === 'overview' || view === 'tasks' || view === 'backup' || view === 'notifications') void refreshStatus();
  }

  async function openEntry(entry: Entry) {
    if (query) {
      search = '';
      current = 'files';
    }
    if (entry.directory) {
      await loadFolder([...location, entry]);
      return;
    }
    clearSelection();
    selected = entry;
    const version = resetPreview();
    // On a phone the details sit below the whole list.
    void tick().then(() => inspector?.scrollIntoView({ block: 'nearest' }));
    if (!previewable.test(entry.name)) {
      void api.preview(null, version).catch(() => {});
      return;
    }
    if (entry.bytes !== null && entry.bytes > 4 * 1024 * 1024) {
      void api.preview(null, version).catch(() => {});
      previewError = 'The image exceeds the 4 MiB preview limit.';
      return;
    }
    try {
      const data = await api.preview(entry.href, version);
      if (version !== previewVersion) return;
      const bytes = data instanceof ArrayBuffer ? data : new Uint8Array(data);
      const type = /\.png$/i.test(entry.name) ? 'image/png' : 'image/jpeg';
      preview = URL.createObjectURL(new Blob([bytes], { type }));
    } catch (reason) {
      if (version === previewVersion) previewError = message(reason);
    }
  }

  async function perform(work: () => Promise<void>) {
    if (busy) return;
    busy = true;
    error = '';
    notice = '';
    try {
      await work();
    } catch (reason) {
      error = message(reason);
    } finally {
      busy = false;
    }
  }

  async function showConnection(connection: Connection, showFiles: boolean) {
    clearSelection();
    ++recordsVersion;
    verified = [];
    offset = 0;
    location = [];
    listing = null;
    status = null;
    host = connection.host;
    pinned = connection.pinned;
    notice = connection.notice ?? '';
    if (showFiles) navigate('files');
    await Promise.all([loadFolder([]), refreshStatus()]);
  }

  async function openConnection(collection: string, showFiles = false) {
    await showConnection(await api.connect(collection), showFiles);
  }

  onMount(() => {
    void perform(async () => {
      reconnecting = true;
      pairingBusy = true;
      let connection;
      try {
        connection = await api.reconnect();
      } finally {
        pairingBusy = false;
        reconnecting = false;
      }
      if (connection) await showConnection(connection, current === 'add');
    });
  });

  const connect = () => perform(() => openConnection(endpoint.trim(), true));
  const addFiles = () => perform(async () => {
    try {
      const added = await api.chooseFiles();
      notice = [
        added.queued && `${files(added.queued)} added to the backup queue.`,
        added.waiting && `${files(added.waiting)} not queued yet. Run the backup queue when your NAS is reachable.`,
        added.alreadyBackedUp && `${files(added.alreadyBackedUp)} already backed up.`,
        added.replacedOnNas && `${files(added.replacedOnNas)} backed up before, but the NAS now has a different file under that name. To back up again, add a renamed copy.`,
        added.unchecked && `${files(added.unchecked)} backed up before, but OpenNAS couldn’t check that the NAS still has ${added.unchecked === 1 ? 'it' : 'them'}. Add again when your NAS is reachable.`,
      ].filter(Boolean).join(' ');
    } finally {
      await refreshStatus();
    }
  });
  const runBackup = (resume: boolean) => perform(async () => {
    running = true;
    const timer = setInterval(() => void refreshStatus(), 1000);
    try {
      const result = await api.run(resume);
      if (result.stopped) notice = 'Backup run paused. Run the queue again to continue.';
      if (current === 'backup') await loadVerified(0);
      if (current === 'files') await loadFolder(location);
      await refreshStatus();
      // Loading a folder clears the last error, so this comes last.
      if (!result.stopped && result.notBackedUp) {
        const next = status?.pausedReason ? `Backups are paused · ${status.pausedReason}` :
          'Check that your NAS is on and reachable, then run the backup queue again.';
        error = `${notBackedUp(result.notBackedUp)} ${next}`;
      }
    } finally {
      clearInterval(timer);
      running = false;
      stopping = false;
      await refreshStatus();
    }
  });
  async function pauseBackup() {
    stopping = true;
    try {
      await api.pause();
    } catch (reason) {
      error = message(reason);
      stopping = false;
    }
  }
  async function download(entry: Entry, work: (href: string) => Promise<string | null | void>) {
    if (downloading) return;
    downloading = true;
    downloadNote = '';
    downloadFailed = false;
    let note = '';
    try {
      note = await work(entry.href) ?? '';
    } catch (reason) {
      note = message(reason);
      downloadFailed = true;
    } finally {
      downloading = false;
      if (selected?.href === entry.href) downloadNote = note;
    }
  }
  function cancelDownload() {
    void api.cancelDownload().catch(() => {});
  }
  const restore = (id: string) => perform(async () => {
    notice = await api.restore(id) ?? '';
  });
</script>

{#snippet navigation(group: typeof library | typeof management)}
  <ul>
    {#each group as item (item.id)}
      <li><button type="button" aria-current={!query && (current === item.id || (current === 'add' && item.id === 'control')) ? 'page' : undefined} disabled={!canNavigate(item.id) || (!host && item.id !== 'control')} onclick={() => navigate(item.id)}>{item.label}</button></li>
    {/each}
  </ul>
{/snippet}

<header class="top">
  <div class="brand">
    {#if android}<img class="brand-mark" src={androidLogo} width="29" height="29" alt="">
    {:else}<span aria-hidden="true" class="brand-mark"></span>{/if}
    OpenNAS
  </div>
  <label class="search"><span aria-hidden="true">⌕</span><input type="search" aria-label="Search the open folder and workspace" placeholder="Search this folder and workspace" bind:value={search} disabled={!host || current === 'add' || current === 'manual'}></label>
  <button class="button" disabled={!host || pairingBusy} onclick={() => navigate('notifications')}>Notifications{alertCount ? ` · ${alertCount}` : ''}</button>
</header>

<div class="workspace">
  <nav aria-label="Workspace" class="sidebar">
    <div class="device"><strong>{host || 'NAS connection'}</strong><span class:online={host}>{host ? 'Connected via HTTPS' : 'Disconnected'}</span></div>
    <h2>Library</h2>
    {@render navigation(library)}
    <h2>Manage NAS</h2>
    {@render navigation(management)}
  </nav>

  <main>
    <header class="view-heading">
      <div>
        {#if current !== 'add' && current !== 'manual'}<p class="eyebrow">{host || 'Workspace'}</p>{/if}
        <h1>{query ? 'Search results' : title}</h1>
      </div>
      {#if host && !query && current === 'files'}<button class="button primary" onclick={addFiles} disabled={busy}>Back up files</button>{/if}
    </header>

    {#if error}<p class="message error" role="alert">{error}</p>{/if}
    {#if notice}<p class="message good" role="status">{notice}</p>{/if}

    {#if current === 'add'}
      <AddNas bind:busy={pairingBusy} connect={openConnection} open={() => navigate('files')} manual={android ? undefined : () => navigate('manual')} />
    {:else if current === 'manual'}
        <form class="connect panel" onsubmit={(event) => { event.preventDefault(); void connect(); }}>
          <label>WebDAV collection URL<input type="url" placeholder="https://nas.example/dav/" autocomplete="off" bind:value={endpoint} required></label>
          <p>Save the account in the system credential store using OpenNAS’s <code>--save-credentials</code> command.</p>
          <div class="actions"><button class="button primary" disabled={busy}>{busy ? 'Connecting…' : 'Connect'}</button><button class="button" type="button" onclick={() => navigate('add')} disabled={busy}>Back to Add NAS</button></div>
        </form>
    {:else if query || current === 'files' || current === 'photos' || current === 'music'}
      {#if query && matchingPages.length}
        <div class="matches" aria-label="Matching destinations">
          {#each matchingPages as page (page.id)}<button class="button" onclick={() => navigate(page.id)}>{page.label}</button>{/each}
        </div>
      {/if}
      <div class="browser">
        <section class="file-list" aria-label="Files" aria-busy={loading}>
          <div class="path">
            <button onclick={() => loadFolder([])}>Root</button>
            {#each location as dir, index (dir.href)}
              <span aria-hidden="true">/</span><button onclick={() => loadFolder(location.slice(0, index + 1))}>{dir.name}</button>
            {/each}
            <button class="refresh" onclick={() => loadFolder(location)} disabled={loading}>Refresh</button>
          </div>
          {#if listing?.truncated}
            <p class="message">This folder is too big to list in full. Showing {quantity.format(entries.length)} of its items. Other files, and possibly folders, are missing here. Search covers only what is shown. To reach the rest, move some items into subfolders on your NAS.</p>
          {/if}
          {#if listing?.skippedInvalid}
            <p class="message">{quantity.format(listing.skippedInvalid)} {listing.skippedInvalid === 1 ? 'item has a name' : 'items have names'} OpenNAS can’t use and {listing.skippedInvalid === 1 ? 'isn’t' : 'aren’t'} shown.</p>
          {/if}
          {#if listing?.duplicates}
            <p class="message">Conflicting server entries omitted: {listing.duplicates}</p>
          {/if}
          {#if visibleEntries.length}
            <table aria-label="Files in the current folder">
              <thead><tr><th scope="col">Name</th><th scope="col">Size</th><th scope="col">Modified</th></tr></thead>
              <tbody>
                {#each visibleEntries.slice(0, rows) as entry (entry.href)}
                  <tr class:active={selected?.href === entry.href}>
                    <td><button class="file" aria-pressed={entry.directory ? undefined : selected?.href === entry.href} onclick={() => openEntry(entry)}><span class:folder={entry.directory} class="file-icon" aria-hidden="true"></span>{entry.name}</button></td>
                    <td>{size(entry.bytes)}</td><td>{date(entry.modifiedAt)}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
            {#if visibleEntries.length > rows}
              <div class="actions more"><button class="button" onclick={() => { rows += rowStep; }}>Show more</button><span class="muted">{quantity.format(rows)} of {quantity.format(visibleEntries.length)} shown. Search looks through all of them.</span></div>
            {/if}
          {:else}
            <p class="empty">{loading ? 'Loading files…' : query ? 'No matching files in this folder.' : 'No files to show in this folder.'}</p>
          {/if}
        </section>

        <aside class="inspector" bind:this={inspector}>
          {#if selected && (!query || visibleEntries.some(entry => entry.href === selected?.href))}
            <p class="eyebrow">File details</p>
            <h2>{selected.name}</h2>
            <div class="actions">
              {#if downloading}
                <span role="status">Downloading {size(selected.bytes)}…</span>
                <button class="button" onclick={cancelDownload}>Cancel</button>
              {:else}
                {#if android}<button class="button primary" onclick={() => selected && download(selected, api.open)}>Open</button>{/if}
                <button class="button" class:primary={!android} onclick={() => selected && download(selected, api.save)}>Save a copy</button>
                <button class="button" onclick={() => navigate('backup')}>Find verified backups</button>
              {/if}
            </div>
            {#if downloadNote}<p class="message" class:error={downloadFailed} class:good={!downloadFailed} role={downloadFailed ? 'alert' : 'status'}>{downloadNote}</p>{/if}
            {#if preview}<img src={preview} alt={`Preview of ${selected.name}`} />
            {:else if previewError}<p class="muted">{previewError}</p>{/if}
            <dl><div><dt>Path</dt><dd>{selected.path}</dd></div><div><dt>Size</dt><dd>{size(selected.bytes)}</dd></div><div><dt>Modified</dt><dd>{date(selected.modifiedAt)}</dd></div></dl>
          {:else}
            <p class="eyebrow">File details</p>
            <p class="muted">Select a file to inspect it.</p>
          {/if}
        </aside>
      </div>
    {:else if current === 'backup'}
      <section class="panels" aria-label="Verified backups">
        <div class="panel">
          <div class="row"><div><h2>Verified backups</h2><p>{verifiedLabel} by OpenNAS.</p></div><button class="button primary" onclick={addFiles} disabled={busy}>Back up files</button></div>
          {#each verified as file (file.id)}
            <div class="record row"><div><strong>{file.path}</strong><p>{size(file.bytes)} · Verified {date(file.verifiedAt)}</p></div><button class="button" onclick={() => restore(file.id)} disabled={busy}>Restore a copy</button></div>
          {:else}
            <p class="empty">No verified files on this page.</p>
          {/each}
          {#if offset || verified.length === pageSize}<div class="actions"><button class="button" disabled={!offset} onclick={() => loadVerified(offset - pageSize)}>Previous</button><button class="button" disabled={verified.length < pageSize} onclick={() => loadVerified(offset + pageSize)}>Next</button></div>{/if}
        </div>
        <button class="button" onclick={() => navigate('tasks')}>Open Task Manager</button>
      </section>
    {:else if current === 'tasks' || current === 'overview' || current === 'notifications'}
      <section class="panels" aria-label={title}>
        {#if current === 'overview'}
          <div class="panel"><h2>{host}</h2><p class="online">Connected via HTTPS</p><div class="actions"><button class="button" onclick={() => navigate('files')}>Browse files</button><button class="button" onclick={() => navigate('storage')}>Storage</button></div></div>
        {/if}
        {#if current === 'notifications'}
          <div class="panel"><h2>Backup alerts</h2>{#if status?.pausedReason}<p>Backup paused · {status.pausedReason}</p>{/if}{#if status?.alerts}<p>{notBackedUp(status.alerts)} Run the backup queue to try again.</p>{/if}{#if !alertCount}<p>No backup alerts.</p>{:else}<button class="button" onclick={() => navigate('tasks')}>Open Task Manager</button>{/if}</div>
        {:else}
          <div class="panel">
            <div class="row"><h2>Backup activity</h2><button class="button" onclick={refreshStatus}>Refresh</button></div>
            {#if status?.pausedReason}<p class="message">Backup paused · {status.pausedReason}</p>{/if}
            {#if status?.alerts && !running && !error}<p class="message">{notBackedUp(status.alerts)}</p>{/if}
            {#if status?.counts.length}
              <dl class="counts">{#each status.counts as [state, count] (state)}<div><dt>{state}</dt><dd>{count}</dd></div>{/each}</dl>
            {:else}<p>No backup activity yet.</p>{/if}
            <div class="actions"><button class="button primary" onclick={() => runBackup(Boolean(status?.pausedReason))} disabled={busy}>{busy ? 'Working…' : status?.pausedReason ? 'Resume backups' : 'Run backup queue'}</button><button class="button" onclick={addFiles} disabled={busy}>Choose files</button>{#if running}<button class="button" onclick={pauseBackup} disabled={stopping}>{stopping ? 'Pausing…' : 'Pause backup run'}</button>{/if}</div>
          </div>
        {/if}
      </section>
    {:else}
      <section class="panels" aria-label={title}>
        {#if current === 'control'}
          <div class="panel">
            <h2>Connection</h2>
            {#if host}
              <p class="online">Connected to {host} via HTTPS.</p>
              <p>TLS trust: {pinned ? 'Pinned certificate' : 'System certificate store'}</p>
            {/if}
            <div class="actions"><button class="button" disabled={busy} onclick={() => navigate('add')}>Add NAS</button></div>
          </div>
          {#if android}
            <details class="panel privacy-policy">
              <summary>Privacy policy</summary>
              <div>
                {#each privacyParagraphs as paragraph}
                  <p>{paragraph}</p>
                {/each}
              </div>
            </details>
          {/if}
        {:else if current === 'storage'}
          <div class="panel"><h2>Storage and health</h2><p>This connection does not expose NAS volume capacity, drive health, temperature, or resource usage.</p></div>
        {:else if current === 'apps'}
          <div class="panel"><h2>NAS apps</h2><p>Manage installed apps such as Docker and Jellyfin through your NAS’s own interface.</p></div>
        {:else}
          <div class="panel"><h2>NAS recycle bin</h2><p>Use your NAS’s own interface to view or recover deleted items.</p></div>
        {/if}
      </section>
    {/if}
  </main>
</div>

<footer>
  <button disabled={!host || pairingBusy} onclick={() => navigate('tasks')}>Task Manager{status?.pausedReason ? ' · Paused' : ''}</button>
  <span>{host ? verifiedLabel : 'No NAS connected'}</span>
</footer>
