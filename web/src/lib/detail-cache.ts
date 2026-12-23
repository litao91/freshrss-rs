/**
 * A small session cache of article details, so walking back and forth between articles is instant
 * and the next article can be fetched while the current one is being read.
 *
 * The cache holds the exact object the reading pane rendered, which is deliberate: a label added or
 * a full-text body fetched while reading stays on the copy a later visit finds. Entries are dropped
 * after a few minutes so an upstream edit picked up by a refresh is not hidden behind a stale body
 * for a whole session.
 */
import { api, type EntryDetail, type EntryListParams } from './api';

const MAX_ENTRIES = 8;
const TTL_MS = 5 * 60_000;

const cache = new Map<string, { at: number; detail: EntryDetail }>();
const inflight = new Map<string, Promise<EntryDetail | null>>();

/** The cached detail for an article, or null. Rendering promotes it via storeDetail. */
export function cachedDetail(id: string): EntryDetail | null {
  const hit = cache.get(id);
  if (!hit) return null;
  if (Date.now() - hit.at > TTL_MS) {
    cache.delete(id);
    return null;
  }
  return hit.detail;
}

export function storeDetail(id: string, detail: EntryDetail): void {
  // Promoting a prefetched or revisited article must not extend its freshness.
  const at = cache.get(id)?.at ?? Date.now();
  cache.delete(id);
  cache.set(id, { at, detail });
  while (cache.size > MAX_ENTRIES) {
    const oldest = cache.keys().next().value;
    if (oldest === undefined) break;
    cache.delete(oldest);
  }
}

/** A fetch already on its way for this article, so a click does not start a second one. */
export function inflightDetail(id: string): Promise<EntryDetail | null> | null {
  return inflight.get(id) ?? null;
}

/** Fetches an article into the cache without marking it read or touching the pane. */
export function prefetchDetail(id: string, params: EntryListParams): void {
  if (cachedDetail(id) || inflight.has(id)) return;
  const p = api
    .entry(id, params)
    .then((detail) => {
      storeDetail(id, detail);
      return detail;
    })
    .catch(() => null)
    .finally(() => inflight.delete(id));
  inflight.set(id, p);
}
