<script lang="ts">
  import { onMount } from 'svelte';
  import { hotkey } from 'svelte-widgets/attachments';
  import type { CategoryNode, Direction, FeedNode } from './lib/api';
  import { t } from './lib/i18n';
  import { initPrefs, setDrawerOpen, toggleFocus, toggleNavForViewport } from './lib/prefs.svelte';
  import { bootstrap, isSignedIn, refreshTree, session, tree } from './lib/session.svelte';
  import { notifyError } from './lib/toast.svelte';
  import { scopeTitle, selectEntry, selectScope, toggleReadFilter, view, isReading, type Scope } from './lib/view.svelte';

  import Auth from './components/Auth.svelte';
  import EntryList from './components/EntryList.svelte';
  import NavTree from './components/NavTree.svelte';
  import type ReadingPane from './components/ReadingPane.svelte';
  import Toast from './components/Toast.svelte';
  import TopBar from './components/TopBar.svelte';
  import AddDialog from './components/dialogs/AddDialog.svelte';
  import FeedDialog from './components/dialogs/FeedDialog.svelte';
  import FolderDialog from './components/dialogs/FolderDialog.svelte';
  import HelpDialog from './components/dialogs/HelpDialog.svelte';
  import ImportDialog from './components/dialogs/ImportDialog.svelte';
  import MarkAllDialog from './components/dialogs/MarkAllDialog.svelte';
  import PackagesDialog from './components/dialogs/PackagesDialog.svelte';
  import ProblemsDialog from './components/dialogs/ProblemsDialog.svelte';

  import { entries, loadMore, markReadFrom, reload as reloadEntries, setRead, setStarred } from './lib/entries.svelte';
  import { combo, SHORTCUTS, type Shortcut } from './lib/keys';
  import { nudgeSize } from './lib/prefs.svelte';
  import { refreshJob, resumeRefresh, startRefresh, stopPolling } from './lib/refresh.svelte';

  let search = $state('');

  // `undefined` means closed; `null` means "create a new folder".
  let folderDialog = $state<CategoryNode | null | undefined>(undefined);
  /** `undefined` means closed; a feed node opens `#rd-feed-dialog` for it. */
  let feedDialog = $state<FeedNode | undefined>(undefined);
  let addDialogOpen = $state(false);
  let problemsDialogOpen = $state(false);
  let helpDialogOpen = $state(false);
  let markAllDialogOpen = $state(false);
  let importDialogOpen = $state(false);
  let packagesDialogOpen = $state(false);

  let topBar: TopBar | undefined = $state();
  let entryList: EntryList | undefined = $state();
  let readingPane: ReadingPane | undefined = $state();

  /**
   * The pane's module, fetched once. It stays out of the boot bundle — it pulls in DOMPurify, which
   * the list never needs — but is warmed in idle time once the first page of rows lands, so the
   * first article a reader opens does not wait on a chunk download before it can start fetching.
   */
  type PaneModule = typeof import('./components/ReadingPane.svelte');
  let panePromise: Promise<PaneModule> | null = null;
  function paneModule(): Promise<PaneModule> {
    return (panePromise ??= import('./components/ReadingPane.svelte'));
  }
  let paneWarm = false;
  $effect(() => {
    if (paneWarm || entries.items.length === 0) return;
    paneWarm = true;
    requestIdleCallback(() => void paneModule(), { timeout: 2000 });
  });

  /** The row the keyboard is on, which is not necessarily the one that is open. */
  let highlighted = $state<string | null>(null);

  /**
   * The row the "mark above/below" gestures work from.
   *
   * Computed here rather than in each of the four places that need it — the two shortcuts, the list
   * toolbar menu, the row menu and the reading pane — so they cannot disagree about which row the
   * reader means.
   */
  const anchorId = $derived(view.selectedEntryId ?? highlighted);

  /**
   * Reads the query string into a scope.
   *
   * The reference reader's sidebar links are `?feed=`, `?folder=`, `?view=starred` and `?label=`,
   * so mirroring them means a pasted link and the browser's back button both work.
   */
  function scopeFromLocation(): Scope {
    const params = new URLSearchParams(window.location.search);
    const search = params.get('search');
    if (search) return { kind: 'search', query: search };

    const feed = params.get('feed');
    if (feed) {
      const found = findFeed(feed);
      return { kind: 'feed', id: feed, name: found?.name ?? 'Feed' };
    }

    const folder = params.get('folder');
    if (folder) {
      const found = tree.data?.categories.find((c) => c.id === folder);
      return { kind: 'category', id: folder, name: found?.name ?? 'Folder' };
    }

    const label = params.get('label');
    if (label) {
      const found = tree.data?.counts.labels.find((l) => l.id === label);
      return { kind: 'label', id: label, name: found?.name ?? 'Label' };
    }

    if (params.get('view') === 'starred') return { kind: 'starred' };
    return { kind: 'main' };
  }

  function findFeed(id: string): FeedNode | undefined {
    if (!tree.data) return undefined;
    for (const category of tree.data.categories) {
      const hit = category.feeds.find((f) => f.id === id);
      if (hit) return hit;
    }
    return tree.data.orphans.find((f) => f.id === id);
  }

  function syncScopeFromUrl(): void {
    selectScope(scopeFromLocation());
  }

  /**
   * Moves the keyboard cursor by `delta` rows, opening the article it lands on.
   *
   * The list is the source of truth for order, so `j` and `k` follow whatever sort is on screen rather
   * than a separate notion of "next". At the end of the loaded pages the next one is fetched, which is
   * what makes reading by keyboard work past the first screenful.
   */
  function move(delta: number): void {
    const items = entries.items;
    if (items.length === 0) return;
    const current = items.findIndex((e) => e.id === (highlighted ?? view.selectedEntryId));
    let next = current < 0 ? (delta > 0 ? 0 : items.length - 1) : current + delta;

    if (next >= items.length) {
      if (!entries.hasMore) return;
      void loadMore().then(() => {
        if (next < entries.items.length) select(entries.items[next].id);
      });
      return;
    }
    if (next < 0) next = 0;
    select(items[next].id);
  }

  function select(id: string): void {
    highlighted = id;
    selectEntry(id);
    void entryList?.revealSelected();
  }

  /**
   * Marks read everything on one side of the row the keyboard is on.
   *
   * A no-op with no anchor rather than a complaint: `m` and `s` are silent in the same situation,
   * and a binding that scolds the reader for not having moved yet is one they stop pressing.
   */
  function markFrom(direction: Direction): void {
    if (anchorId === null) return;
    void markReadFrom(anchorId, direction);
  }

  /**
   * The whole keyboard map's dispatcher.
   *
   * Matching the chord, ignoring keystrokes that belong to a text field and preventing the default
   * all belong to the `hotkey` attachment now; what stays here is the part only the app knows —
   * which half of the map applies to the state the reader is in, and what each binding does.
   */
  function run(shortcut: Shortcut): void {
    const reading = isReading();
    if (reading && !shortcut.reading) return;
    if (!reading && !shortcut.list) return;

    const ids = (): string[] => (anchorId ? [anchorId] : []);

    switch (shortcut.key) {
      case 'j':
        // `j` and `Shift+J` are two bindings that share a key, so the modifier decides between
        // moving one row and marking every row below it.
        if (shortcut.shift) markFrom('below');
        else if (reading) void readingPane?.goNext();
        else move(1);
        break;
      case 'k':
        if (shortcut.shift) markFrom('above');
        else if (reading) readingPane?.goPrev();
        else move(-1);
        break;
      case 'Enter': {
        // Let a focused control activate natively (row, suggestion, dialog button); only open the
        // highlighted row when focus is not on an interactive element.
        const ae = document.activeElement;
        const interactive =
          ae instanceof HTMLElement &&
          (ae.tagName === 'BUTTON' ||
            ae.tagName === 'A' ||
            ae.tagName === 'SELECT' ||
            ae.getAttribute('role') === 'option' ||
            !!ae.closest('dialog, .rd-search-suggest'));
        if (!interactive && highlighted) selectEntry(highlighted);
        break;
      }
      case 'Escape':
        // Back to the list. An open menu or panel claims the key first and stops it propagating,
        // so this only ever sees an Escape nothing above it wanted.
        selectEntry(null);
        highlighted = null;
        break;
      case 's': {
        const list = ids();
        if (list.length === 0) break;
        const entry = entries.items.find((e) => e.id === list[0]);
        void setStarred(list, !(entry?.is_favorite ?? false));
        break;
      }
      case 'm': {
        const list = ids();
        if (list.length === 0) break;
        const entry = entries.items.find((e) => e.id === list[0]);
        void setRead(list, !(entry?.is_read ?? false));
        break;
      }
      case 'v':
        readingPane?.openOriginal();
        break;
      case 'u':
        toggleReadFilter();
        break;
      case 'a':
        // Confirmation first: the action marks every article the filters select read server-side,
        // not just the loaded pages, and the dialog is what shows the scope and the count.
        markAllDialogOpen = true;
        break;
      case 'r':
        onRefresh();
        break;
      case 'f':
        toggleFocus();
        break;
      case 'b':
        toggleNavForViewport();
        break;
      case '+':
        nudgeSize(1);
        break;
      case '-':
        nudgeSize(-1);
        break;
      case '/':
        topBar?.focusSearch();
        break;
      case '?':
        helpDialogOpen = true;
        break;
      default:
        break;
    }
  }

  /**
   * `SHORTCUTS` as library bindings, built once.
   *
   * The table stays the single source of truth — the help dialog reads the same rows — and `combo`
   * is the one place a binding's table spelling and its parsed spelling meet.
   */
  const bindings = SHORTCUTS.map((shortcut) => ({
    keys: combo(shortcut),
    handler: () => run(shortcut),
    // Escape is the one binding that must not prevent the default: the default is a native
    // `<dialog>` closing itself, and swallowing the key would leave an open panel stranded until
    // a second press. The dispatcher no-ops on Escape outside reading mode anyway.
    // Escape must reach native dialog dismissal; Enter must reach native button/form activation.
    prevent_default: shortcut.key !== 'Escape' && shortcut.key !== 'Enter',
  }));

  onMount(() => {
    initPrefs();
    window.addEventListener('popstate', syncScopeFromUrl);

    void bootstrap().then(() => {
      // The tree has to exist before the URL can resolve feed and folder ids to names.
      syncScopeFromUrl();
      // A refresh job started before a page reload is still running server-side; picking it back
      // up here is what makes the spinner survive the reload instead of reporting idle.
      if (isSignedIn()) void resumeRefresh();
    });

    return () => {
      window.removeEventListener('popstate', syncScopeFromUrl);
    };
  });

  // The refresh poller is a module-level timer; teardown must not leave it running.
  $effect(() => {
    return () => stopPolling();
  });

  async function reload(): Promise<void> {
    try {
      await refreshTree();
      syncScopeFromUrl();
    } catch (err) {
      notifyError(err instanceof Error ? err.message : t('app.couldNotReload'));
    }
  }

  /**
   * Picks up new feeds and articles after a dialog changed something, without touching the scope:
   * unlike `reload`, a reader with an article open keeps reading it.
   */
  async function refreshData(): Promise<void> {
    try {
      await refreshTree();
    } catch (err) {
      notifyError(err instanceof Error ? err.message : t('app.couldNotReload'));
    }
    await reloadEntries();
  }

  function onSearchSubmit(query: string): void {
    const scope: Scope = query ? { kind: 'search', query } : { kind: 'main' };
    selectScope(scope);
    const url = query ? `/?search=${encodeURIComponent(query)}` : '/';
    window.history.pushState({}, '', url);
  }

  function onRefresh(): void {
    // Enqueues the server-side job; the store polls it and guards against a second start.
    void startRefresh();
  }

  const title = $derived(scopeTitle(view.scope));

  /** Whether any feed is subscribed, so an empty list can offer to add one rather than just report. */
  const hasFeeds = $derived(
    (tree.data?.categories.some((c) => c.feeds.length > 0) ?? false) ||
      (tree.data?.orphans.length ?? 0) > 0,
  );

</script>

<svelte:head>
  <title>{isSignedIn() ? `${title} · freshrss-rs` : 'Sign in · freshrss-rs'}</title>
</svelte:head>

{#if session.loading}
  <div class="rd-auth">
    <div class="rd-auth-card">
      <div class="rd-boot">
        <svg class="brand-mark" viewBox="8 4 48 55" aria-hidden="true" focusable="false">
          <path class="brand-mark-ink" d="M10.5 22h10v20h-10z"></path>
          <path
            class="brand-mark-accent"
            d="M12.5 12H28.5C38.5 12 46.5 11 53.5 6C49.5 18 39.5 23 26.5 23H10.5V14A2 2 0 0 1 12.5 12Z"
          ></path>
          <path class="brand-mark-ink" d="M10.5 27H24.5C32.5 27 37.5 26 42.5 22C39.5 32 32.5 37 22.5 37H10.5Z"></path>
          <path class="brand-mark-accent" d="M10.5 40H20.5V46C20.5 52.5 16 56.5 10.5 57Z"></path>
        </svg>
        <span class="rd-spinner rd-spinner--lg" aria-hidden="true"></span>
        <span class="rd-boot-label">{t('common.loading')}</span>
      </div>
    </div>
  </div>
{:else if !isSignedIn()}
  <Auth />
{:else}
  <div class="rd-app" class:is-reading={isReading()} {@attach hotkey({ bindings, global: true })}>
    <TopBar
      bind:this={topBar}
      bind:search
      onSearch={onSearchSubmit}
      onRefresh={onRefresh}
      onShowShortcuts={() => (helpDialogOpen = true)}
      refreshing={refreshJob.running}
    />

    <NavTree
      onAddSubscription={() => (addDialogOpen = true)}
      onShowProblems={() => (problemsDialogOpen = true)}
      onManageFolder={(folder) => (folderDialog = folder)}
      onManageFeed={(feed) => (feedDialog = feed)}
      onShowPackages={() => (packagesDialogOpen = true)}
      onImportOpml={() => (importDialogOpen = true)}
    />

    <div class="rd-scrim" role="presentation" onclick={() => setDrawerOpen(false)}></div>

    <EntryList
      bind:this={entryList}
      selectedId={view.selectedEntryId}
      anchorId={anchorId}
      hasFeeds={hasFeeds}
      onOpen={(id) => {
        highlighted = id;
        selectEntry(id);
      }}
      onMarkAll={() => (markAllDialogOpen = true)}
      onAddSubscription={() => (addDialogOpen = true)}
    />

    {#if view.selectedEntryId}
      <!-- Warmed in idle time after the list lands; see `paneModule`. -->
      {#await paneModule()}
        <div class="rd-read rd-read-pending">
          <span class="rd-spinner rd-spinner--lg" aria-hidden="true"></span>
        </div>
      {:then mod}
        <mod.default
          bind:this={readingPane}
          entryId={view.selectedEntryId}
          onBack={() => {
            selectEntry(null);
            highlighted = null;
          }}
          onNavigate={select}
        />
      {/await}
    {/if}

    <FolderDialog folder={folderDialog} onclose={() => (folderDialog = undefined)} onChanged={reload} />
    <FeedDialog feed={feedDialog} onclose={() => (feedDialog = undefined)} onChanged={refreshData} />
    <AddDialog open={addDialogOpen} onclose={() => (addDialogOpen = false)} onChanged={refreshData} />
    <ProblemsDialog
      open={problemsDialogOpen}
      onclose={() => (problemsDialogOpen = false)}
      onChanged={refreshData}
    />
    <HelpDialog open={helpDialogOpen} onclose={() => (helpDialogOpen = false)} />
    <MarkAllDialog open={markAllDialogOpen} onclose={() => (markAllDialogOpen = false)} />
    <ImportDialog
      open={importDialogOpen}
      onclose={() => (importDialogOpen = false)}
      onChanged={refreshData}
    />
    <PackagesDialog
      open={packagesDialogOpen}
      onclose={() => (packagesDialogOpen = false)}
      onChanged={refreshData}
    />
  </div>
{/if}

<Toast />
