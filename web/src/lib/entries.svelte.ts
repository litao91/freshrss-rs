/**
 * The paged article list.
 *
 * Holds the rows, the cursor, the snapshot fence and the in-flight request, and is the only place that
 * talks to `GET /entries`. The components render it; the shortcuts drive it.
 *
 * Two things here are easy to get wrong and are handled deliberately:
 *
 * **Races.** Changing folder while a page is loading would otherwise let the slower response land last
 * and show articles from the folder the reader left. Every fetch aborts the previous one, and a
 * response is discarded if the listing it belongs to is no longer current.
 *
 * **The snapshot fence.** `id_max` is captured from the first page and sent back on every page after
 * it, so an article ingested while the reader scrolls cannot become the newest row and shift every
 * following page by one. It is cleared whenever the listing restarts, which is how "show me what is
 * new" happens.
 */

import { SvelteMap } from 'svelte/reactivity';
import {
  api,
  type Direction,
  type EntryListParams,
  type EntrySummary,
  type EntryPage,
} from './api';
import { tf } from './i18n';
import { notify, notifyError } from './toast.svelte';
import { scheduleTreeSync } from './session.svelte';
import { scopeId, scopeParam, view } from './view.svelte';

/** Rows per page. The server caps this at 500; 40 is about two screens at the default density. */
export const PAGE_SIZE = 40;

export const entries = $state({
  items: [] as EntrySummary[],
  cursor: null as string | null,
  hasMore: false,
  /** The snapshot fence for the current listing, or null before the first page arrives. */
  idMax: null as string | null,
  unreadInScope: 0,
  loading: false,
  loadingMore: false,
  error: null as string | null,
});

// The list is replaced or appended to, never reordered in place. Index each page once so
// navigation and row actions stay independent of how far the reader has scrolled.
const positions = new SvelteMap<string, number>();

export function entryIndex(id: string | null): number {
  return id === null ? -1 : (positions.get(id) ?? -1);
}

export function entryById(id: string): EntrySummary | undefined {
  return entries.items[entryIndex(id)];
}

let controller: AbortController | null = null;

/**
 * A token identifying the listing currently on screen.
 *
 * Compared rather than the parameters themselves: a reader who switches away and back to the same
 * folder is starting a new listing, and the old response must not land in it.
 */
let generation = 0;

/** The request parameters for the current view, minus the cursor and the fence. */
export function listParams(): EntryListParams {
  const params: EntryListParams = {
    scope: scopeParam(view.scope),
    limit: PAGE_SIZE,
    sort: view.sort,
    order: view.order,
  };
  const id = scopeId(view.scope);
  if (id !== undefined) params.id = id;
  if (view.readFilter === 'unread') params.read = 'unread';
  if (view.scope.kind === 'starred') params.starred = 'yes';
  if (view.scope.kind === 'search') params.search = view.scope.query;
  return params;
}

/** Starts a new listing from the top, discarding whatever was loaded. */
export async function reload(): Promise<void> {
  controller?.abort();
  controller = new AbortController();
  const mine = ++generation;

  moreInFlight = null;
  entries.loadingMore = false;
  entries.loading = true;
  entries.error = null;
  entries.cursor = null;
  entries.idMax = null;

  try {
    const page = await api.entries(listParams(), controller.signal);
    if (mine !== generation) return;
    apply(page, false);
  } catch (err) {
    if (mine !== generation || isAbort(err)) return;
    entries.error = message(err);
    positions.clear();
    entries.items = [];
    entries.hasMore = false;
  } finally {
    if (mine === generation) entries.loading = false;
  }
}

/** The page being fetched, so that a second caller waits for the one already in flight. */
let moreInFlight: Promise<void> | null = null;

/**
 * Appends the next page, if there is one.
 *
 * Resolves with the request already in flight rather than at once. The reading pane calls this when
 * the reader walks off the last loaded row, and a scroll to the bottom of the list has usually asked
 * for that same page a moment earlier; returning immediately there would leave the pane with no new
 * row to move to and the reader pressing `Next` a second time to find out.
 */
export function loadMore(): Promise<void> {
  if (moreInFlight) return moreInFlight;
  const cursor = entries.cursor;
  if (!entries.hasMore || entries.loading || cursor === null) return Promise.resolve();
  const mine = generation;
  moreInFlight = appendPage(cursor).finally(() => {
    if (mine === generation) {
      moreInFlight = null;
      entries.loadingMore = false;
    }
  });
  return moreInFlight;
}

async function appendPage(cursor: string): Promise<void> {
  const mine = generation;
  entries.loadingMore = true;
  try {
    const page = await api.entries(
      { ...listParams(), cursor, id_max: entries.idMax ?? undefined, include_unread: false },
      controller?.signal,
    );
    if (mine !== generation) return;
    apply(page, true);
  } catch (err) {
    if (mine !== generation || isAbort(err)) return;
    notifyError(message(err));
  }
}

function apply(page: EntryPage, append: boolean): void {
  if (!append) {
    positions.clear();
    entries.items = [];
    entries.idMax = page.id_max;
    entries.unreadInScope = page.unread_in_scope ?? 0;
  }
  for (const item of page.items) {
    if (positions.has(item.id)) continue;
    positions.set(item.id, entries.items.length);
    entries.items.push(item);
  }
  entries.cursor = page.cursor;
  entries.hasMore = page.has_more;
}

/** True when the list has nothing to show and nothing is coming. */
export function isEmpty(): boolean {
  return !entries.loading && entries.items.length === 0 && entries.error === null;
}

// --- mutations --------------------------------------------------------------

/**
 * Marks articles read or unread.
 *
 * Optimistic: the row changes immediately and the request confirms afterwards. Reverting on failure is
 * the point of keeping the previous values rather than re-fetching, which would also lose the reader's
 * scroll position.
 */
export async function setRead(ids: string[], read: boolean): Promise<void> {
  const changed: EntrySummary[] = [];
  patch(ids, (entry) => {
    if (entry.is_read === read) return;
    changed.push(entry);
    entry.is_read = read;
  });
  const mine = generation;
  try {
    await (read ? api.markRead(ids) : api.markUnread(ids));
    if (mine === generation) {
      entries.unreadInScope = Math.max(0, entries.unreadInScope + (read ? -changed.length : changed.length));
    }
    scheduleTreeSync();
  } catch (err) {
    for (const entry of changed) entry.is_read = !read;
    notifyError(message(err));
  }
}

export async function setStarred(ids: string[], starred: boolean): Promise<void> {
  patch(ids, (e) => (e.is_favorite = starred));
  try {
    await (starred ? api.star(ids) : api.unstar(ids));
    scheduleTreeSync();
  } catch (err) {
    patch(ids, (e) => (e.is_favorite = !starred));
    notifyError(message(err));
  }
}

/**
 * Marks everything the current filters select read — not everything loaded.
 *
 * The button says "all", and a reader who has scrolled nine pages has only loaded nine.
 */
export async function markAllRead(): Promise<number> {
  const params = listParams();
  // `mark-all-read` takes the same filters but ignores paging and sort.
  delete params.limit;
  delete params.sort;
  delete params.order;
  try {
    const { marked } = await api.markAllRead({
      ...params,
      id_max: entries.idMax ?? undefined,
    });
    for (const entry of entries.items) entry.is_read = true;
    entries.unreadInScope = 0;
    scheduleTreeSync();
    // An unread-filtered list must also drop the rows that just became read.
    if (view.readFilter === 'unread') await reload();
    return marked;
  } catch (err) {
    notifyError(message(err));
    return 0;
  }
}

/**
 * Marks read everything the current filters select on one side of `anchor`.
 *
 * The server places the anchor, not the client, for the reason `markAllRead` gives: the rows a
 * reader has not scrolled to are exactly the ones a slice of `items` would miss. The sort and order
 * travel with the request because they are what place it — "above" in a `sort=title` listing is a
 * different set of articles than "above" in a `sort=id` one.
 *
 * Deliberately no `reload()` on the way out, unlike `markAllRead`. Restarting the listing scrolls
 * the reader back to the top, which is the one thing this gesture must not do: they anchored
 * themselves at a row and expect to still be there. Rows that became read stay visible under the
 * unread filter, exactly as they do after the row-level toggle.
 */
export async function markReadFrom(anchor: string, direction: Direction): Promise<number> {
  const params = listParams();
  // Paging is irrelevant to an update; the sort is not, so only the page size goes.
  delete params.limit;
  try {
    const { marked } = await api.markAllRead({
      ...params,
      id_max: entries.idMax ?? undefined,
      anchor,
      direction,
    });
    const at = entryIndex(anchor);
    if (at < 0) {
      // A deep link into the reading pane can anchor on an article this listing never loaded, and
      // then there is no local way to tell which side of it a row falls. The server has just
      // answered, so ask it again rather than leave rows claiming to be unread that are not.
      await reload();
    } else {
      const side =
        direction === 'above' ? entries.items.slice(0, at) : entries.items.slice(at + 1);
      for (const entry of side) entry.is_read = true;
    }
    // `marked` counts rows that actually flipped, so it is the right thing to take off the scope's
    // unread total — and the right number to report.
    entries.unreadInScope = Math.max(0, entries.unreadInScope - marked);
    scheduleTreeSync();
    // Reported here rather than by the caller because there are four callers — the two shortcuts,
    // the toolbar menu, the row menu and the reading pane. `markAllRead` leaves it to its dialog
    // only because a dialog is already the thing giving the reader feedback.
    if (marked > 0) notify(tf('markall.doneCount', { n: marked }));
    return marked;
  } catch (err) {
    notifyError(message(err));
    return 0;
  }
}

function patch(ids: string[], change: (entry: EntrySummary) => void): void {
  for (const id of ids) {
    const entry = entryById(id);
    if (entry) change(entry);
  }
}

/** Replaces one row's labels, after a successful add or remove. */
export function setLabels(id: string, labels: { id: string; name: string }[]): void {
  const entry = entryById(id);
  if (entry) entry.labels = labels;
  // The sidebar's label badges count labelled unread articles, so they move with this too.
  scheduleTreeSync();
}

// --- helpers ----------------------------------------------------------------

function isAbort(err: unknown): boolean {
  return err instanceof DOMException && err.name === 'AbortError';
}

function message(err: unknown): string {
  return err instanceof Error ? err.message : 'Something went wrong';
}
