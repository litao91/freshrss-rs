<script lang="ts">
  /**
   * The list pane: `section#icerik.rd-list`.
   */
  import { tick, untrack } from 'svelte';
  import { ActionMenu, ButtonGroup, VirtualList, type CmdAction } from 'svelte-widgets';
  import { format_shortcut } from 'svelte-widgets/shortcuts';
  import { mediaUrl, type EntrySummary } from '../lib/api';
  import {
    entries,
    entryIndex,
    isEmpty,
    loadMore,
    markReadFrom,
    reload,
    setRead,
    setStarred,
  } from '../lib/entries.svelte';
  import { contrastInk, formatCount, formatListTime } from '../lib/format';
  import { t } from '../lib/i18n';
  import { prefs } from '../lib/prefs.svelte';
  import { tree } from '../lib/session.svelte';
  import { resetScroll, revealWindow } from '../lib/scroll';
  import {
    SORT_LABELS,
    scopeTitle,
    setSort,
    toggleOrder,
    toggleReadFilter,
    view,
    type Order,
    type ReadFilter,
    type SortKey,
  } from '../lib/view.svelte';

  let {
    selectedId,
    anchorId,
    hasFeeds,
    onOpen,
    onMarkAll,
    onAddSubscription,
  }: {
    selectedId: string | null;
    /** The row the "mark above/below" actions work from; null while the keyboard is nowhere. */
    anchorId: string | null;
    /** Whether the reader follows any feed at all, so an empty corpus can offer to add one. */
    hasFeeds: boolean;
    onOpen: (id: string) => void;
    /** Asks App to open `#rd-markall-dialog`: marking everything read needs a confirmation. */
    onMarkAll: () => void;
    /** Opens `#rd-add-dialog`, offered when there is nothing subscribed yet. */
    onAddSubscription: () => void;
  } = $props();

  let scrollEl: HTMLDivElement | undefined = $state();

  const title = $derived(scopeTitle(view.scope));
  const unreadLabel = $derived(formatCount(entries.unreadInScope));

  // The reader can stay open overnight. Update the masthead at local midnight.
  let today = $state.raw(new Date());
  const dateline = $derived(
    today.toLocaleDateString(prefs.language, { weekday: 'long', month: 'long', day: 'numeric' }),
  );

  $effect(() => {
    const midnight = new Date(today.getFullYear(), today.getMonth(), today.getDate() + 1);
    const timer = window.setTimeout(() => (today = new Date()), midnight.getTime() - Date.now());
    return () => window.clearTimeout(timer);
  });

  /** Feed identity per row: the sidebar's favicon/letter tile, looked up by feed id. */
  const favicons = $derived.by(() => {
    const map = new Map<string, { url?: string; letter: string; color: string }>();
    for (const category of tree.data?.categories ?? []) {
      for (const feed of category.feeds) map.set(feed.id, feed.favicon);
    }
    for (const feed of tree.data?.orphans ?? []) map.set(feed.id, feed.favicon);
    return map;
  });

  /** Which sorts the segment control offers. The rest are reachable from a saved query. */
  const sorts: SortKey[] = ['id', 'date', 'title', 'feed'];

  /** The sort button's label; `SORT_LABELS` is the English fallback for an untranslated key. */
  function sortLabel(sort: SortKey): string {
    return t(`sort.${sort}`, SORT_LABELS[sort]);
  }

  /** Option lists for the three `ButtonGroup`s. Values only where the snippet supplies the face. */
  const showOptions: { value: ReadFilter }[] = [{ value: 'unread' }, { value: 'all' }];
  const orderOptions: { value: Order }[] = [{ value: 'desc' }, { value: 'asc' }];
  const sortOptions = $derived(sorts.map((value) => ({ value, label: sortLabel(value) })));

  function orderLabel(sort: SortKey, order: Order): string {
    if (sort === 'title' || sort === 'feed') return order === 'asc' ? 'A → Z' : 'Z → A';
    return t(order === 'desc' ? 'list.newestFirst' : 'list.oldestFirst');
  }

  /** The narrow layout combines both sort controls in one native picker. */
  function chooseSort(value: string): void {
    const [sort, order] = value.split('-');
    const key = sorts.find((key) => key === sort);
    if (key && (order === 'asc' || order === 'desc')) setSort(key, order);
  }

  /**
   * One row's height in pixels, which `VirtualList` needs as a number.
   *
   * Read back off a probe rather than restated here: the CSS owns what a row is — the padding, the
   * three fixed line boxes and the hairline between rows, all of it in terms of the density tokens
   * — and a second copy in TypeScript would be a second thing to keep in step. The probe resolves
   * the `calc()` the way only the engine can, because custom properties substitute rather than
   * compute.
   */
  let itemSize = $state(72);

  $effect(() => {
    void prefs.density;
    const probe = document.createElement('div');
    probe.style.height = 'var(--rd-item-h)';
    probe.style.position = 'absolute';
    probe.style.visibility = 'hidden';
    document.body.append(probe);
    const measured = probe.getBoundingClientRect().height;
    probe.remove();
    if (measured <= 0) return;

    // Keep the same row at the top when changing density partway through the list.
    const el = untrack(() => scrollEl);
    const offset = el ? el.scrollTop / untrack(() => itemSize) : 0;
    itemSize = measured;
    if (el && offset > 0) {
      void tick().then(() => el.scrollTo({ top: offset * measured }));
    }
  });

  /**
   * Loads the next page as the windowed rows approach the end of what is loaded.
   *
   * The sentinel and its IntersectionObserver went with the `<ul>`: inside a virtual list there is
   * no element at the end of the data to observe, only a spacer as tall as everything. A scroll
   * handler on the list's own container is the same 400px of lookahead the observer had, and
   * `loadMore` still guards against queueing pages faster than they land.
   */
  let listScrollTick = false;
  function onListScroll(event: Event): void {
    const el = event.currentTarget as HTMLElement;
    if (listScrollTick) return;
    listScrollTick = true;
    requestAnimationFrame(() => {
      listScrollTick = false;
      if (el.scrollHeight - el.scrollTop - el.clientHeight < 400) void loadMore();
    });
  }

  // Restart the listing whenever the slice of the corpus or the way it is ordered changes.
  $effect(() => {
    // Reading each field inside the effect is what subscribes to it.
    void view.scope;
    void view.readFilter;
    void view.sort;
    void view.order;
    // A restarted listing starts at the top: keeping the old offset drops the reader into the
    // middle of a feed they just chose, at a row nobody selected. Keyed to the same four fields as
    // the restart — and deliberately not to `entries.items`, or an appended page would yank them
    // back up mid-read.
    // Binding the scroller when the first rows arrive must not request that page again.
    untrack(() => {
      if (scrollEl) resetScroll(scrollEl);
    });
    void reload();
  });

  function open(entry: EntrySummary): void {
    onOpen(entry.id);
    // Opening an article is the moment a reader stops caring about it being unread. Doing it here
    // rather than in the reading pane means the list updates even if the body fetch fails.
    if (!entry.is_read) void setRead([entry.id], true);
  }

  async function toggleStar(entry: EntrySummary): Promise<void> {
    await setStarred([entry.id], !entry.is_favorite);
  }

  async function toggleRead(entry: EntrySummary): Promise<void> {
    await setRead([entry.id], !entry.is_read);
  }

  /** One entry in a mark-above/below menu. */
  interface MarkAction extends CmdAction {
    /** A Remixicon glyph. svelte-widgets ships its own icon set; this reader keeps Feeddi's. */
    icon: string;
  }

  /**
   * The two anchored actions, for one known row.
   *
   * Both menus are built from this, so the toolbar and a right-click cannot offer different things.
   * `shortcut` is rendered as `<kbd>` hints by `ActionMenu` and names the binding `keys.ts` holds —
   * a third copy of the pairing would be a third thing to keep in step.
   */
  function markActions(anchor: string): MarkAction[] {
    return [
      {
        id: 'above',
        label: t('list.markAbove'),
        icon: 'ri-arrow-up-double-line',
        shortcut: 'Shift+K',
        action: () => void markReadFrom(anchor, 'above'),
      },
      {
        id: 'below',
        label: t('list.markBelow'),
        icon: 'ri-arrow-down-double-line',
        shortcut: 'Shift+J',
        action: () => void markReadFrom(anchor, 'below'),
      },
    ];
  }

  /**
   * An empty list is how the toolbar menu says "there is nothing to anchor on": `ActionMenu` refuses
   * to open when it has no actions and sets `aria-disabled` on the trigger, which `.rd-btn` already
   * renders as dimmed and unclickable.
   */
  const toolbarActions = $derived(anchorId === null ? [] : markActions(anchorId));

  /** Where the last right-click landed. Setting it back to null is what closes the row menu. */
  let rowMenu = $state<{ x: number; y: number } | null>(null);
  /** The row it landed on, which is what the menu anchors to rather than the keyboard cursor. */
  let rowMenuAnchor = $state<string | null>(null);
  const rowActions = $derived(rowMenuAnchor === null ? [] : markActions(rowMenuAnchor));

  /**
   * Works out which row a right-click belongs to.
   *
   * Found by walking up from the target rather than by a handler on each row, because a right-click
   * on the list's own padding belongs to no article and must not quietly re-anchor the menu on
   * whatever row was clicked last. Clearing the anchor is what makes `ActionMenu` fall through to
   * the browser's own menu there.
   */
  function onListContextMenu(event: MouseEvent): void {
    const row = (event.target as Element | null)?.closest<HTMLElement>('.rd-item');
    // A row's own id is `rd-item-<entry id>`, which `revealSelected` already addresses it by.
    rowMenuAnchor = row ? row.id.slice('rd-item-'.length) : null;
  }

  /** Scrolls the selected row into view after `j`/`k`, without yanking the list when it is already visible. */
  export async function revealSelected(): Promise<void> {
    await tick();
    if (!selectedId || !scrollEl) return;
    const index = entryIndex(selectedId);
    if (index < 0) return;
    // By index rather than by element: under windowing the row may not be rendered at all, and its
    // position is arithmetic either way.
    revealWindow(scrollEl, index * itemSize, itemSize);
  }
</script>

<section id="icerik" class="rd-list" class:is-reloading={entries.loading && entries.items.length > 0}>
  {#snippet showOption({ option }: { option: { value: ReadFilter } })}
    {#if option.value === 'unread'}
      {t('list.unread')}
      {#key unreadLabel}
        <span class="rd-segment-count rd-tick">{unreadLabel}</span>
      {/key}
    {:else}
      {t('list.all')}
    {/if}
  {/snippet}

  {#snippet orderOption({ option }: { option: { value: Order } })}
    <i class={option.value === 'desc' ? 'ri-sort-desc' : 'ri-sort-asc'} aria-hidden="true"></i>
    <span class="rd-sr">{orderLabel(view.sort, option.value)}</span>
  {/snippet}

  {#snippet markItem({ action }: { action: MarkAction })}
    <span class="rd-mark-item">
      <i class={action.icon} aria-hidden="true"></i>
      <span class="rd-mark-item-label">{action.label}</span>
      {#if action.shortcut}
        <span class="rd-kbd" aria-hidden="true">
          {#each format_shortcut(action.shortcut) as part, index (index)}
            <kbd>{part}</kbd>
          {/each}
        </span>
      {/if}
    </span>
  {/snippet}

  <div class="rd-list-head">
    <div class="rd-list-title-row">
      <div class="rd-list-heading">
        <div class="rd-dateline">{dateline}</div>
        {#key title}
          <h1 id="rd-list-title" class="rd-list-title" title={title}>{title}</h1>
        {/key}
      </div>
      {#if entries.loading}
        <span class="rd-spinner" role="status" aria-label={t('common.loading')}></span>
      {/if}
    </div>

    <div class="rd-list-tools">
      <ButtonGroup
        class="rd-segments rd-show"
        label={t('list.showAria')}
        options={showOptions}
        value={view.readFilter}
        option={showOption}
        on_change={(value: ReadFilter | null) => {
          if (value && value !== view.readFilter) toggleReadFilter();
        }}
      />

      <ButtonGroup
        class="rd-segments rd-sort"
        label={t('list.sortAria')}
        options={sortOptions}
        value={view.sort}
        on_change={(value: SortKey | null) => {
          if (value) setSort(value);
        }}
      />

      <ButtonGroup
        class="rd-segments rd-order"
        label={t('list.orderAria')}
        options={orderOptions}
        value={view.order}
        option={orderOption}
        on_change={(value: Order | null) => {
          if (value && value !== view.order) toggleOrder();
        }}
      />

      <label class="rd-sort-picker" title={t('list.sortAria')}>
        <i class={view.order === 'desc' ? 'ri-sort-desc' : 'ri-sort-asc'} aria-hidden="true"></i>
        <span aria-hidden="true">{view.sort === 'id' ? t('list.dateAdded') : sortLabel(view.sort)}</span>
        <i class="ri-arrow-down-s-line" aria-hidden="true"></i>
        <select
          aria-label={t('list.sortAria')}
          value={view.sort + '-' + view.order}
          onchange={(event) => chooseSort(event.currentTarget.value)}
        >
          {#each sorts as sort (sort)}
            {@const label = sort === 'id' ? t('list.dateAdded') : sortLabel(sort)}
            <optgroup label={label}>
              {#each orderOptions as { value } (value)}
                <option value={sort + '-' + value}>{label} · {orderLabel(sort, value)}</option>
              {/each}
            </optgroup>
          {/each}
        </select>
      </label>
    </div>

    <div class="rd-list-actions">
      <button
        class="rd-btn rd-btn--quiet"
        type="button"
        title={t('list.markAll')}
        aria-label={t('list.markAll')}
        onclick={onMarkAll}
      >
        <i class="ri-check-double-line" aria-hidden="true"></i>
        <span>{t('list.markAll')}</span>
      </button>

      <!-- `dismiss_on: 'press'` is load-bearing, not a preference. It moves the menu off the
           browser's own light-dismiss and onto the library's, which claims Escape and stops it
           propagating — without that, App's global Escape handler both cancels the popover's
           default dismissal and closes the article underneath the menu. It also dismisses on
           `pointerdown`, so a right-click away closes it the way an OS menu would. -->
      <ActionMenu
        actions={toolbarActions}
        placement="bottom"
        align="end"
        dismiss={{ dismiss_on: 'press' }}
        item={markItem}
      >
        {#snippet trigger(props)}
          <button
            class="rd-btn rd-btn--quiet rd-mark-menu"
            type="button"
            title={anchorId === null ? t('list.needAnchor') : t('list.markMenu')}
            {...props}
          >
            <i class="ri-more-2-line" aria-hidden="true"></i>
            <span class="rd-sr">{t('list.markMenu')}</span>
          </button>
        {/snippet}
      </ActionMenu>
    </div>
  </div>

  {#if entries.loading && entries.items.length > 0}
    <div class="rd-list-loading rd-bar" aria-hidden="true"></div>
  {/if}

  <!-- The region a right-click applies to. `ActionMenu` wraps this in a `display: contents` div
       of its own, so the list's layout is untouched, and it owns the popover, the deferral that
       stops Chromium light-dismissing it within the same gesture, and the arrow-key and focus
       handling. Empty `rowActions` — a right-click that landed on no row — makes it fall
       through to the browser's own menu. -->
  <ActionMenu
    trigger="region"
    bind:at={rowMenu}
    actions={rowActions}
    dismiss={{ dismiss_on: 'press' }}
    item={markItem}
  >
    {#if entries.error}
      <div class="rd-list-empty">
        <span class="rd-empty-icon"><i class="ri-error-warning-line" aria-hidden="true"></i></span>
        <p>{entries.error}</p>
        <div class="rd-empty-actions">
          <button class="rd-btn" type="button" onclick={() => void reload()}>{t('common.tryAgain')}</button>
        </div>
      </div>
    {:else if entries.loading && entries.items.length === 0}
      <div class="rd-skeleton-list" aria-busy="true">
        <span class="rd-sr">{t('common.loading')}</span>
        {#each Array(9) as _, i (i)}
          <div class="rd-skeleton-row" aria-hidden="true">
            <span class="rd-skeleton-bar rd-skeleton-meta"></span>
            <span class="rd-skeleton-bar rd-skeleton-title"></span>
            <span class="rd-skeleton-bar rd-skeleton-summary"></span>
          </div>
        {/each}
      </div>
    {:else if isEmpty()}
      <div class="rd-list-empty">
        {#if !hasFeeds}
          <span class="rd-empty-icon"><i class="ri-rss-line" aria-hidden="true"></i></span>
          <p class="rd-empty-title">{t('list.noFeedsYet')}</p>
          <p class="rd-hint">{t('list.noFeedsYetHint')}</p>
          <div class="rd-empty-actions">
            <button class="rd-btn rd-btn--primary" type="button" onclick={onAddSubscription}>
              <i class="ri-add-line" aria-hidden="true"></i>
              {t('nav.addSubscription')}
            </button>
          </div>
        {:else if view.readFilter === 'unread'}
          <span class="rd-empty-icon"><i class="ri-check-double-line" aria-hidden="true"></i></span>
          <p class="rd-empty-title">{t('list.nothingUnread')}</p>
          <p class="rd-hint">{t('list.nothingUnreadHint')}</p>
          <div class="rd-empty-actions">
            <button class="rd-btn" type="button" onclick={toggleReadFilter}>{t('list.showAll')}</button>
          </div>
        {:else}
          <span class="rd-empty-icon"><i class="ri-inbox-line" aria-hidden="true"></i></span>
          <p class="rd-empty-title">{t('list.noMatches')}</p>
        {/if}
      </div>
    {:else}
      <!-- `VirtualList` renders only the rows beside the scroll position, inside a spacer as tall
           as the whole listing, so a few thousand articles cost a few dozen elements. Every row is
           exactly `itemSize` tall — see the probe above and `--rd-item-h` in app.css — because
           that is the one thing windowing has to know to place its window. -->
      <VirtualList
        id="rd-list-scroll"
        class="rd-list-body rd-items"
        bind:element={scrollEl}
        items={entries.items}
        item_size={itemSize}
        overscan={6}
        key={(entry) => entry.id}
        onscroll={onListScroll}
        oncontextmenu={onListContextMenu}
      >
        {#snippet children(entry)}
          {@const fav = favicons.get(entry.feed_id)}
          <div
            id="rd-item-{entry.id}"
            class="rd-item"
            class:is-read={entry.is_read}
            class:is-unread={!entry.is_read}
            class:is-selected={entry.id === selectedId}
          >
            <span
              class="rd-item-avatar rd-item-avatar--letter"
              style:background={fav?.color}
              style:color={contrastInk(fav?.color)}
              aria-hidden="true"
            >
              {fav?.letter ?? entry.feed_name.charAt(0)}
              {#if fav?.url}
                <img
                  class="rd-item-avatar-img"
                  src={fav.url}
                  alt=""
                  loading="lazy"
                  fetchpriority="low"
                  onerror={(e) => {
                    (e.currentTarget as HTMLImageElement).style.display = 'none';
                  }}
                />
              {/if}
            </span>
            <button
              class="rd-item-btn"
              type="button"
              aria-current={entry.id === selectedId ? 'true' : undefined}
              onclick={() => open(entry)}
            >
              <span class="rd-item-meta">
                {#if !entry.is_read}
                  <span class="rd-dot" aria-hidden="true"></span>
                  <span class="rd-sr">{t('list.unreadSr')}</span>
                {/if}
                <span class="rd-item-feed">
                  {#if entry.thumbnail}
                    <img
                      class="rd-item-media"
                      src={mediaUrl(entry.thumbnail, entry.link)}
                      alt=""
                      loading="lazy"
                      fetchpriority="low"
                      onerror={(e) => {
                        (e.currentTarget as HTMLImageElement).style.display = 'none';
                      }}
                    />
                  {:else if entry.has_media}
                    <i class="ri-play-circle-line rd-item-media" aria-hidden="true"></i>
                  {/if}
                  {entry.feed_name}
                  {#if entry.is_updated}
                    <i class="ri-pencil-line" title={t('list.updatedUpstream')} aria-hidden="true"></i>
                  {/if}
                </span>
                <time datetime={new Date(entry.date * 1000).toISOString()} title={new Date(entry.date * 1000).toLocaleString()}>
                  {formatListTime(entry.date)}
                </time>
              </span>
              <span class="rd-item-title">{entry.title}</span>
              {#if prefs.density !== 'sikisik' && entry.summary}
                <span class="rd-item-summary">{entry.summary}</span>
              {/if}
            </button>

            <button
              class="rd-star"
              class:is-starred={entry.is_favorite}
              type="button"
              title={entry.is_favorite ? t('list.unstarTitle') : t('list.starTitle')}
              aria-pressed={entry.is_favorite}
              onclick={() => void toggleStar(entry)}
            >
              <i class={entry.is_favorite ? 'ri-star-fill' : 'ri-star-line'} aria-hidden="true"></i>
              <span class="rd-sr">{t('list.starSr')}</span>
            </button>

            <button
              class="rd-star rd-read-toggle"
              type="button"
              title={entry.is_read ? t('list.markUnreadTitle') : t('list.markReadTitle')}
              onclick={() => void toggleRead(entry)}
            >
              <i class={entry.is_read ? 'ri-mail-line' : 'ri-mail-unread-line'} aria-hidden="true"></i>
              <span class="rd-sr">{entry.is_read ? t('list.markUnreadSr') : t('list.markReadSr')}</span>
            </button>
          </div>
        {/snippet}
      </VirtualList>
    {/if}
  </ActionMenu>

  {#if entries.items.length > 0 || entries.loadingMore}
    <div class="rd-list-end">
      {#if entries.loadingMore}
        <i class="ri-loader-4-line rd-spin" aria-hidden="true"></i>
        {t('list.loadingMore')}
      {:else if entries.hasMore}
        <button class="rd-btn rd-btn--quiet" type="button" onclick={() => void loadMore()}>
          {t('list.loadMore')}
        </button>
      {:else}
        <span class="rd-hint">{t('list.endOfList')}</span>
      {/if}
    </div>
  {/if}
</section>
