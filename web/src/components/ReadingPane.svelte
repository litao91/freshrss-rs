<script module lang="ts">
  import type { EntryDetail } from '../lib/api';

  /**
   * Sanitized bodies, keyed by the detail they were cleaned from. Module-level so closing and
   * reopening the pane does not pay for a sanitize again; the WeakMap lets a forgotten article's
   * body go with it.
   */
  const cleanCache = new WeakMap<EntryDetail, { html: string; via: string; out: string }>();
</script>

<script lang="ts">
  /**
   * The reading pane: `section.rd-read`.
   *
   * This is the one component that renders HTML from a feed, and it is the whole XSS surface of the
   * application. The body has already been sanitized on ingest by `ammonia`, and Svelte escapes
   * everything it interpolates — but `{@html}` bypasses that, so the body is passed through DOMPurify
   * here as well. Two independent filters is deliberate: a mistake in either one is survivable, and a
   * feed parser is exactly the kind of code where a mistake is eventually found.
   */
  import { onDestroy, untrack } from 'svelte';
  import DOMPurify from 'dompurify';
  import { ActionButton, CopyButton } from 'svelte-widgets';
  import { api, mediaUrl } from '../lib/api';
  import {
    entries,
    entryById,
    entryIndex,
    listParams,
    loadMore,
    markReadFrom,
    setLabels,
    setRead,
    setStarred,
  } from '../lib/entries.svelte';
  import { formatFullTime, readingMinutes } from '../lib/format';
  import { cachedDetail, inflightDetail, prefetchDetail, storeDetail } from '../lib/detail-cache';
  import { t, tf } from '../lib/i18n';
  import { notifyError } from '../lib/toast.svelte';
  import { prefs, toggleFocus } from '../lib/prefs.svelte';
  import { resetScroll, scrollToTop } from '../lib/scroll';

  let {
    entryId,
    onBack,
    onNavigate,
  }: {
    entryId: string;
    onBack: () => void;
    /** Asks the list to move the selection to another article. */
    onNavigate: (id: string) => void;
  } = $props();

  let detail = $state<EntryDetail | null>(null);
  let loading = $state(false);
  let error = $state<string | null>(null);
  /** Whether the pane shows the scraped full article rather than the feed's own body. */
  let showFull = $state(false);
  let fetchingFull = $state(false);
  let refetchingFull = $state(false);
  let scrollEl: HTMLElement | undefined = $state();
  let proseEl: HTMLDivElement | undefined = $state();
  /** Whether the reader has scrolled far enough down that a way back to the top is worth offering. */
  let showTop = $state(false);
  let readScrollTick = false;
  let controller: AbortController | null = null;

  // Closing the pane must not leave a fetch running against a component that no longer exists.
  onDestroy(() => controller?.abort());

  /**
   * `ActionButton` keeps a hidden sizer holding the width of every state's label, so the button
   * cannot resize mid-flight. These two are icon-only and draw their own glyph from the `children`
   * snippet, so the labels are emptied — otherwise the sizer would reserve the width of the word
   * "Working…" inside a square 2.15rem button.
   */
  const NO_LABELS = { ready: '', pending: '', success: '', error: '' };

  /**
   * Configured once rather than per render.
   *
   * `USE_PROFILES.html` keeps the SVG and MathML allowances out: an article body has no business
   * containing either, and both have been a source of mXSS. Links get `rel` and `target` added below
   * rather than being allowed to carry their own, so a feed cannot open a tab or drop the referrer
   * policy the reader expects.
   */
  DOMPurify.addHook('afterSanitizeAttributes', (node) => {
    if (node instanceof HTMLAnchorElement && node.hasAttribute('href')) {
      node.target = '_blank';
      node.rel = 'noopener noreferrer';
    }
    // Media starts paused and without a poster download, which is what the sanitizer on the server
    // already asked for; repeating it here means a body that reached the DOM by another route is safe.
    if (node instanceof HTMLMediaElement) {
      node.preload = 'none';
      node.removeAttribute('autoplay');
    }
    if (node instanceof HTMLImageElement) {
      // Decode off the main thread so a big photo never blocks the scroll or the entrance.
      node.decoding = 'async';
      // Only pictures near the viewport fetch, and at low priority: a photo-heavy article must not
      // saturate the browser's per-origin connections and queue the next article's text behind a
      // wall of slow proxy fetches.
      node.loading = 'lazy';
      node.setAttribute('fetchpriority', 'low');
      // Lazy-loading placeholders: a scraped page's `<img src="1x1.gif" data-src="real.jpg">` never
      // runs the script that swaps them, so without this the article is a column of blank boxes.
      // The sanitizer keeps `data-*`, which is what makes the real address recoverable here.
      const lazy =
        node.dataset.src ?? node.dataset.original ?? node.dataset.lazySrc ?? node.dataset.actualsrc;
      if (lazy) node.setAttribute('src', lazy);
      if (node.dataset.srcset) node.setAttribute('srcset', node.dataset.srcset);
      // Remember the publisher's address before proxying: if the proxy is refused, the pane retries
      // the original directly (no referrer) rather than leaving a broken image in the column.
      const src = node.getAttribute('src');
      if (src) {
        if (/^https?:/i.test(src)) node.setAttribute('data-frss-original', src);
        // Stashed rather than set: the text paints first, and an effect below attaches the real
        // addresses once it has, so no image request races the article's entrance.
        node.setAttribute('data-frss-src', mediaUrl(src, mediaVia));
        node.removeAttribute('src');
      }
      const srcset = node.getAttribute('srcset');
      if (srcset) {
        node.setAttribute('data-frss-srcset', proxySrcset(srcset));
        node.removeAttribute('srcset');
      }
    }
    // `<picture>` sources carry images and need the same proxying; a media `<source>` (video/audio)
    // must NOT go through it, because the endpoint only serves images.
    if (node instanceof HTMLSourceElement && node.parentElement instanceof HTMLPictureElement) {
      const src = node.getAttribute('src');
      if (src) {
        node.setAttribute('data-frss-src', mediaUrl(src, mediaVia));
        node.removeAttribute('src');
      }
      const srcset = node.getAttribute('srcset');
      if (srcset) {
        node.setAttribute('data-frss-srcset', proxySrcset(srcset));
        node.removeAttribute('srcset');
      }
    }
    if (node instanceof HTMLVideoElement) {
      const poster = node.getAttribute('poster');
      if (poster) {
        node.setAttribute('data-frss-poster', mediaUrl(poster, mediaVia));
        node.removeAttribute('poster');
      }
    }
  });

  /** Routes every candidate of a `srcset` through the media proxy, keeping its descriptors. */
  function proxySrcset(value: string): string {
    return value
      .split(',')
      .map((part) => {
        const [url, ...rest] = part.trim().split(/\s+/);
        return [mediaUrl(url, mediaVia), ...rest].join(' ');
      })
      .join(', ');
  }

  /** The article the body being sanitized belongs to; the hook above routes its images through it. */
  let mediaVia = '';

  const clean = (html: string, via: string): string => {
    mediaVia = via;
    return DOMPurify.sanitize(html, {
      USE_PROFILES: { html: true },
      ADD_ATTR: ['target', 'rel', 'controls', 'preload', 'sandbox', 'allowfullscreen'],
    });
  };

  /**
   * The prose, sanitized. Derived so it recomputes only when the article or the mode changes.
   *
   * The full article is preferred once asked for: it is what the reader asked to read, and the
   * feed's body stays one toggle away rather than being replaced.
   *
   * Sanitizing a long body is a hundred-millisecond main-thread task, so the result is kept against
   * the detail it came from: walking back to an article, or any re-render of the same body, reuses
   * the cleaned HTML instead of paying for it again.
   */
  const body = $derived.by(() => {
    if (!detail) return '';
    const useFull = showFull && !!detail.entry.full_content;
    const html = (useFull ? detail.entry.full_content : detail.entry.content_html) ?? '';
    const via = detail.entry.link;
    const hit = cleanCache.get(detail);
    if (hit && hit.html === html && hit.via === via) return hit.out;
    const out = clean(html, via);
    cleanCache.set(detail, { html, via, out });
    return out;
  });

  /**
   * The list's copy of the open article, when the list has it.
   *
   * The fetched article and the list row are two copies of the same database row, and a mutation made
   * through the list (`s`, `m`, or clicking the star) updates the row. Without this the read bar's star
   * would keep showing the state the article was fetched with, disagreeing with the list beside it.
   */
  const row = $derived.by(() => {
    const current = detail;
    return current ? entryById(current.entry.id) : undefined;
  });
  const starred = $derived(row?.is_favorite ?? detail?.entry.is_favorite ?? false);
  const read = $derived(row?.is_read ?? detail?.entry.is_read ?? false);
  const readMins = $derived(detail ? readingMinutes(detail.entry.content_text) : 0);

  /**
   * The text paints first, and the images follow without ever owning the whole connection pool.
   *
   * The sanitizer leaves every media address stashed in `data-frss-*` with the element unloaded.
   * Two frames after the prose lands — one to lay out, one to paint — an IntersectionObserver arms
   * the pictures near the viewport, and at most three fetch at once: a browser allows about six
   * connections per origin over HTTP/1.1, and a wall of slow proxy fetches must not leave the next
   * article's text request queued behind it. A finished image hands its slot to the next in line.
   */
  const IMG_SLOTS = 3;
  let imgQueue: HTMLElement[] = [];
  let imgActive = 0;
  let imgObserver: IntersectionObserver | null = null;

  /** Moves a stashed address onto the attribute that actually fetches it. */
  function attachMedia(el: Element): void {
    for (const attr of ['src', 'srcset', 'poster']) {
      const stashed = el.getAttribute(`data-frss-${attr}`);
      if (stashed) {
        el.setAttribute(attr, stashed);
        el.removeAttribute(`data-frss-${attr}`);
      }
    }
  }

  function pumpImages(): void {
    while (imgActive < IMG_SLOTS && imgQueue.length > 0) {
      const el = imgQueue.shift();
      if (!el) break;
      imgActive += 1;
      // A `<picture>`'s sources are one fetch with its img, so they ride along with it.
      const picture = el.closest('picture');
      if (picture) {
        for (const source of picture.querySelectorAll('source')) attachMedia(source);
      }
      attachMedia(el);
      if (el instanceof HTMLImageElement && el.complete && el.hasAttribute('src')) {
        el.classList.add('is-loaded');
        releaseImage(el);
      }
    }
  }

  /** One slot freed per image, however many load/error events a fallback retry produces. */
  function releaseImage(el: Element): void {
    if (!(el instanceof HTMLImageElement) || el.dataset.frssDone === '1') return;
    el.dataset.frssDone = '1';
    imgActive = Math.max(0, imgActive - 1);
    pumpImages();
  }

  $effect(() => {
    void body;
    const prose = proseEl;
    const root = scrollEl;
    if (!prose || !root) return;
    imgQueue = [];
    imgActive = 0;
    let paint = 0;
    const layout = requestAnimationFrame(() => {
      paint = requestAnimationFrame(() => {
        // A poster is one small request with no load event to free a slot, so it does not queue.
        for (const video of prose.querySelectorAll('video[data-frss-poster]')) attachMedia(video);
        const io = new IntersectionObserver(
          (entries) => {
            for (const e of entries) {
              if (!e.isIntersecting) continue;
              imgQueue.push(e.target as HTMLElement);
              io.unobserve(e.target);
            }
            pumpImages();
          },
          { root, rootMargin: '800px 0px' },
        );
        imgObserver = io;
        for (const img of prose.querySelectorAll('img[data-frss-src], img[data-frss-srcset]')) {
          io.observe(img);
        }
      });
    });
    return () => {
      cancelAnimationFrame(layout);
      cancelAnimationFrame(paint);
      imgObserver?.disconnect();
      imgObserver = null;
      imgQueue = [];
      imgActive = 0;
    };
  });

  // The next article is fetched while this one is being read, so `j` and Next render from cache.
  $effect(() => {
    if (detail) prefetchDetail(nextId, { ...listParams(), limit: undefined });
  });

  $effect(() => {
    void entryId;
    untrack(() => void load());
  });

  async function load(): Promise<void> {
    controller?.abort();
    controller = new AbortController();
    const mine = controller.signal;

    loading = true;
    error = null;
    // The mode belongs to the article being read, not to the pane: carrying it across would show
    // one article's scraped body request as though it applied to the next.
    showFull = false;
    fetchingFull = false;
    try {
      // The listing context travels with the request, so prev/next follow the order on screen rather
      // than the order in the database. All of it, not a subset: the neighbours have to come from the
      // listing the reader is looking at, scope and star filter included, or "next" at the end of one
      // feed's page lands in another feed.
      const params = { ...listParams(), limit: undefined };
      // A cached or already-prefetched article renders without a round trip: walking back to the
      // previous article, or forward into one fetched while reading, is instant. The article is
      // held in a local until every read of it is done: this function runs inside the `entryId`
      // effect on a cache hit, and reading `detail` synchronously after writing it there would
      // make the effect invalidate itself forever.
      const ready = cachedDetail(entryId);
      let current: EntryDetail;
      if (ready) {
        current = ready;
      } else {
        // A prefetch that failed resolves null; fall back to a fetch of our own rather than
        // rendering nothing.
        const prefetched = await inflightDetail(entryId);
        if (mine.aborted) return;
        current = prefetched ?? (await api.entry(entryId, params, mine));
        if (mine.aborted) return;
        storeDetail(entryId, current);
      }
      detail = current;
      // A click already marked the row, and cached detail can predate that change. Only
      // keyboard navigation or a deep link should still need the write.
      const entry = entryById(current.entry.id) ?? current.entry;
      if (!entry.is_read) void setRead([entry.id], true);
      // The new article starts at the top, and instantly: gliding up through the tail of the
      // previous one would be motion with nothing to say.
      if (scrollEl) resetScroll(scrollEl);
      showTop = false;
    } catch (err) {
      if (mine.aborted) return;
      error = err instanceof Error ? err.message : 'Could not load the article';
      detail = null;
    } finally {
      if (!mine.aborted) loading = false;
    }
  }

  /**
   * Shows the article body scraped from its own page, fetching it the first time.
   *
   * The server stores what it scraped, so the second click on a later day costs nothing and another
   * device sees the same body; while it has none, this is the one button in the reader that waits on
   * a third-party page, hence its own busy state.
   */
  async function toggleFull(): Promise<void> {
    if (!detail) return;
    if (showFull) {
      showFull = false;
      return;
    }
    if (detail.entry.full_content) {
      showFull = true;
      return;
    }
    fetchingFull = true;
    try {
      const got = await api.fulltext(detail.entry.id);
      if (!detail) return;
      detail.entry.full_content = got.content_html;
      showFull = true;
    } catch (err) {
      notifyError(err instanceof Error ? err.message : 'Could not fetch the full article');
    } finally {
      fetchingFull = false;
    }
  }

  /**
   * Scrapes the article again even though a body is stored.
   *
   * The endpoint always re-fetches; it is the pane that prefers the stored copy. A publisher who
   * fixes a broken page, or a body scraped before the extraction improved, is exactly why someone
   * needs the other half of that arrangement.
   */
  async function refetchFull(): Promise<void> {
    if (!detail) return;
    refetchingFull = true;
    try {
      const got = await api.fulltext(detail.entry.id);
      if (!detail) return;
      detail.entry.full_content = got.content_html;
      showFull = true;
    } catch (err) {
      notifyError(err instanceof Error ? err.message : 'Could not fetch the full article');
    } finally {
      refetchingFull = false;
    }
  }

  /** Reveals the back-to-top button once the reader is well past the article head. */
  function onReadScroll(event: Event): void {
    const el = event.currentTarget as HTMLElement;
    if (readScrollTick) return;
    readScrollTick = true;
    requestAnimationFrame(() => {
      readScrollTick = false;
      showTop = el.scrollTop > 600;
    });
  }

  /**
   * A refused or dead image must not leave a broken-image glyph in the article.
   *
   * First failure: retry the publisher's address directly with no referrer. The browser is a real
   * browser, so the UA- and referer-based hotlink blocks that refused the server proxy often allow
   * it. Second failure: swap in a quiet placeholder so the column reads as "image unavailable"
   * rather than broken. Error events do not bubble, hence the capture-phase listener on the prose.
   */
  /** Fades a photo in once it has decoded; see the `.rd-prose img` opacity rule. */
  function onImageLoad(event: Event): void {
    const img = event.target;
    if (img instanceof HTMLImageElement) {
      img.classList.add('is-loaded');
      releaseImage(img);
    }
  }

  function onImageError(event: Event): void {
    const img = event.target;
    if (!(img instanceof HTMLImageElement)) return;
    releaseImage(img);
    const original = img.dataset.frssOriginal;
    if (img.dataset.frssFallback !== '1' && original && /^https?:/i.test(original)) {
      img.dataset.frssFallback = '1';
      img.removeAttribute('srcset');
      img.referrerPolicy = 'no-referrer';
      img.src = original;
      return;
    }
    const label = img.alt || t('read.imageUnavailable');
    const box = document.createElement('span');
    box.className = 'rd-img-broken';
    box.setAttribute('role', 'img');
    box.setAttribute('aria-label', label);
    box.title = label;
    const icon = document.createElement('i');
    icon.className = 'ri-image-line';
    icon.setAttribute('aria-hidden', 'true');
    const text = document.createElement('span');
    text.textContent = label;
    box.append(icon, text);
    const width = img.getAttribute('width');
    const height = img.getAttribute('height');
    if (width) box.style.width = `${width}px`;
    if (height) box.style.height = `${height}px`;
    img.replaceWith(box);
  }

  function toggleStar(): void {
    if (!detail) return;
    void setStarred([detail.entry.id], !starred);
  }

  function toggleUnread(): void {
    if (!detail) return;
    void setRead([detail.entry.id], !read);
  }

  /**
   * What the copy button puts on the clipboard: the article's address with its title, so a paste
   * into a message carries both. `CopyButton` owns the clipboard write, the secure-context
   * failure and the two-second "copied" flash that the hand-rolled version did by hand.
   */
  const shareText = $derived(
    detail ? (detail.entry.link ? `${detail.entry.title} — ${detail.entry.link}` : detail.entry.title) : '',
  );

  async function addLabel(): Promise<void> {
    if (!detail) return;
    const name = window.prompt('Label name');
    const trimmed = name?.trim();
    if (!trimmed || !detail) return;
    try {
      const labels = await api.addLabels(detail.entry.id, [trimmed]);
      detail.entry.labels = labels;
      setLabels(detail.entry.id, labels);
    } catch (err) {
      notifyError(err instanceof Error ? err.message : 'Could not add the label');
    }
  }

  async function removeLabel(name: string): Promise<void> {
    if (!detail) return;
    try {
      const labels = await api.removeLabel(detail.entry.id, name);
      detail.entry.labels = labels;
      setLabels(detail.entry.id, labels);
    } catch (err) {
      notifyError(err instanceof Error ? err.message : 'Could not remove the label');
    }
  }

  /**
   * The article beside this one, preferring the list on screen.
   *
   * The server computes prev/next from the same filters as the listing — which means that under the
   * "unread" filter, opening an article marks it read and it drops out of the server's answer for its
   * neighbours. The reader still sees it in the list, so the list is the truth while it has the row;
   * the server's value is the fallback for arriving here by a deep link with no list at all.
   */
  function neighbour(direction: -1 | 1): string | null {
    const id = detail?.entry.id;
    if (!id) return null;
    const at = entryIndex(id);
    if (at >= 0) {
      const row = entries.items[at + direction];
      return row ? row.id : null;
    }
    return (direction < 0 ? detail?.prev_id : detail?.next_id) ?? null;
  }

  const prevId = $derived(neighbour(-1));
  const nextId = $derived(neighbour(1));

  /**
   * Sitting on the last loaded row of a listing that has more pages to give.
   *
   * The list ends at the bottom of a page, not at the end of the feed, and `neighbour` can only see
   * rows that have arrived — so without this the fortieth unread article of four hundred grays out
   * `Next` and swallows `j`, with the rest of the listing one request away.
   */
  const pageEnd = $derived(
    detail !== null &&
      nextId === null &&
      entries.hasMore &&
      entries.items[entries.items.length - 1]?.id === detail.entry.id,
  );

  /** Exposed so the shortcuts can move between articles without the pane knowing about the list. */
  export function goPrev(): void {
    const id = prevId;
    if (id) onNavigate(id);
  }

  export async function goNext(): Promise<void> {
    if (nextId) {
      onNavigate(nextId);
      return;
    }
    if (!pageEnd) return;
    // Fetch the page and walk into it, which is what `j` does in the list. Navigating straight to an
    // id the list does not hold would leave the reader reading with no row highlighted and nothing
    // to scroll to, and every step after that would be another id from the server rather than a row.
    await loadMore();
    const at = entryIndex(detail?.entry.id ?? null);
    const row = at < 0 ? undefined : entries.items[at + 1];
    if (row) onNavigate(row.id);
  }

  export function openOriginal(): void {
    if (detail?.entry.link) window.open(detail.entry.link, '_blank', 'noopener,noreferrer');
  }

  /** The playable enclosure, if there is one, for `section.rd-player`. */
  const media = $derived(
    detail?.entry.enclosures.find((e) => {
      const type = (e.type ?? '').toLowerCase();
      return type.startsWith('audio/') || type.startsWith('video/');
    }) ?? null,
  );
  const mediaIsAudio = $derived((media?.type ?? '').toLowerCase().startsWith('audio/'));
</script>

<section class="rd-read" class:is-loading={loading} aria-label={detail?.entry.title ?? 'Article'}>
  <div class="rd-read-bar">
    {#if loading}
      <span class="rd-spinner" role="status" aria-label={t('common.loading')}></span>
    {/if}
    <button class="rd-icon-btn rd-back" type="button" title="Back to list" onclick={onBack}>
      <i class="ri-arrow-left-line" aria-hidden="true"></i>
      <span class="rd-sr">Back to list</span>
    </button>
    <button
      class="rd-icon-btn"
      type="button"
      title="Previous (k)"
      disabled={!prevId}
      onclick={goPrev}
    >
      <i class="ri-arrow-up-s-line" aria-hidden="true"></i>
      <span class="rd-sr">Previous</span>
    </button>
    <button
      class="rd-icon-btn"
      type="button"
      title="Next (j)"
      disabled={!nextId && !pageEnd}
      onclick={() => void goNext()}
    >
      <i class="ri-arrow-down-s-line" aria-hidden="true"></i>
      <span class="rd-sr">Next</span>
    </button>

    <span class="rd-bar-div" aria-hidden="true"></span>
    <span class="rd-read-bar-spacer"></span>

    <button
      class="rd-icon-btn"
      class:is-starred={starred}
      type="button"
      title="Star (s)"
      aria-pressed={starred}
      onclick={toggleStar}
    >
      <i class={starred ? 'ri-star-fill' : 'ri-star-line'} aria-hidden="true"></i>
      <span class="rd-sr">Star</span>
    </button>
    <button
      class="rd-icon-btn"
      type="button"
      title={read ? t('list.markUnreadTitle') : t('list.markReadTitle')}
      onclick={toggleUnread}
    >
      <i class={read ? 'ri-mail-unread-line' : 'ri-mail-line'} aria-hidden="true"></i>
      <span class="rd-sr">{read ? t('list.markUnreadSr') : t('list.markReadSr')}</span>
    </button>
    <!-- Anchored at the open article rather than at the keyboard cursor: in the reading pane the
         article on screen is unambiguously the one the reader means. `ActionButton` keeps the pair
         inert while the request is in flight, which matters because it can touch thousands of rows. -->
    <ActionButton
      class="rd-icon-btn"
      title="Mark all above as read (⇧K)"
      labels={NO_LABELS}
      action={() => markReadFrom(entryId, 'above')}
    >
      {#snippet children({ state })}
        <i
          class={state === 'pending' ? 'ri-loader-4-line is-spinning' : 'ri-arrow-up-double-line'}
          aria-hidden="true"
        ></i>
        <span class="rd-sr">Mark all above as read</span>
      {/snippet}
    </ActionButton>
    <ActionButton
      class="rd-icon-btn"
      title="Mark all below as read (⇧J)"
      labels={NO_LABELS}
      action={() => markReadFrom(entryId, 'below')}
    >
      {#snippet children({ state })}
        <i
          class={state === 'pending' ? 'ri-loader-4-line is-spinning' : 'ri-arrow-down-double-line'}
          aria-hidden="true"
        ></i>
        <span class="rd-sr">Mark all below as read</span>
      {/snippet}
    </ActionButton>
    <span class="rd-bar-div" aria-hidden="true"></span>
    <button class="rd-icon-btn" type="button" title="Add a label" onclick={() => void addLabel()}>
      <i class="ri-price-tag-3-line" aria-hidden="true"></i>
      <span class="rd-sr">Add a label</span>
    </button>
    {#if detail?.entry.link}
      <a class="rd-icon-btn" href={detail.entry.link} target="_blank" rel="noopener noreferrer" title="Open original (v)">
        <i class="ri-external-link-line" aria-hidden="true"></i>
        <span class="rd-sr">Open original</span>
      </a>
    {/if}
    {#if detail?.entry.link}
      <button
        class="rd-icon-btn rd-fulltext-btn"
        type="button"
        title={showFull ? 'Show the feed’s version' : 'Show the full article'}
        aria-pressed={showFull}
        aria-busy={fetchingFull}
        disabled={fetchingFull}
        onclick={() => void toggleFull()}
      >
        <i class={fetchingFull ? 'ri-loader-4-line is-spinning' : showFull ? 'ri-file-text-line' : 'ri-article-line'}></i>
        <span class="rd-sr">{showFull ? 'Show the feed’s version' : 'Show the full article'}</span>
      </button>
      {#if showFull || detail?.entry.full_content}
        <button
          class="rd-icon-btn rd-fulltext-refetch"
          type="button"
          title="Re-fetch the full article"
          aria-busy={refetchingFull}
          disabled={refetchingFull || fetchingFull}
          onclick={() => void refetchFull()}
        >
          <i class={refetchingFull ? 'ri-loader-4-line is-spinning' : 'ri-refresh-line'}></i>
          <span class="rd-sr">Re-fetch the full article</span>
        </button>
      {/if}
    {/if}
    <span class="rd-bar-div" aria-hidden="true"></span>
    <CopyButton
      class="rd-icon-btn rd-share-btn"
      title="Share"
      content={shareText}
      on_copy_error={() => notifyError('The browser would not let us copy the link')}
    >
      {#snippet children({ state })}
        <i class={state === 'success' ? 'ri-check-line' : 'ri-share-line'} aria-hidden="true"></i>
        <span class="rd-sr">{state === 'success' ? 'Copied' : 'Share'}</span>
      {/snippet}
    </CopyButton>
    <button class="rd-icon-btn rd-focus-btn" type="button" title="Focus mode (f)" onclick={toggleFocus}>
      <i class={prefs.focus ? 'ri-fullscreen-exit-line' : 'ri-fullscreen-line'} aria-hidden="true"></i>
      <span class="rd-sr">Focus mode</span>
    </button>
  </div>

  <div id="rd-read-scroll" class="rd-read-scroll" bind:this={scrollEl} onscroll={onReadScroll}>
    {#if loading && detail}
      <div class="rd-read-loading rd-bar" aria-hidden="true"></div>
    {/if}
    <div class="rd-read-progress" aria-hidden="true"></div>
    {#if error}
      <div class="rd-list-empty">
        <span class="rd-empty-icon"><i class="ri-error-warning-line" aria-hidden="true"></i></span>
        <p>{error}</p>
        <div class="rd-empty-actions">
          <button class="rd-btn" type="button" onclick={() => void load()}>{t('common.tryAgain')}</button>
        </div>
      </div>
    {:else if loading && !detail}
      <div class="rd-skeleton-article" aria-busy="true">
        <span class="rd-sr">{t('common.loading')}</span>
        <span class="rd-skeleton-bar rd-skeleton-kicker" aria-hidden="true"></span>
        <span class="rd-skeleton-bar rd-skeleton-h1" aria-hidden="true"></span>
        <span class="rd-skeleton-bar rd-skeleton-h1" style:width="72%" aria-hidden="true"></span>
        <span class="rd-skeleton-bar rd-skeleton-byline" aria-hidden="true"></span>
        <div class="rd-skeleton-prose" aria-hidden="true">
          {#each Array(9) as _, i (i)}
            <span class="rd-skeleton-bar" style:width="{i % 3 === 2 ? 60 : i % 3 === 1 ? 92 : 100}%"></span>
          {/each}
        </div>
      </div>
    {:else if detail}
      {#key entryId}
      <article class="rd-article">
        <header class="rd-article-head">
          <a
            class="rd-article-feed"
            href={detail.feed.website || detail.entry.link || '#'}
            target="_blank"
            rel="noopener noreferrer"
          >
            <i class="ri-rss-line" aria-hidden="true"></i>
            {detail.feed.name}
          </a>
          <h1 class="rd-article-title">
            {#if detail.entry.link}
              <a href={detail.entry.link} target="_blank" rel="noopener noreferrer">{detail.entry.title}</a>
            {:else}
              {detail.entry.title}
            {/if}
          </h1>
          <p class="rd-article-byline">
            {#if detail.entry.author}
              <span class="rd-article-author">{detail.entry.author}</span>
            {/if}
            <time datetime={new Date(detail.entry.date * 1000).toISOString()}>
              {formatFullTime(detail.entry.date)}
            </time>
            {#if readMins > 0}
              <span class="rd-article-readtime">
                <i class="ri-time-line" aria-hidden="true"></i>
                {tf('read.minRead', { n: readMins })}
              </span>
            {/if}
            {#if detail.entry.is_updated}
              <span class="rd-updated" title={t('read.updatedTitle')}>{t('read.updated')}</span>
            {/if}
          </p>
        </header>

        <!-- The one `{@html}` in the application. Sanitized above, and sanitized on ingest. -->
        <div class="rd-prose" bind:this={proseEl} onerrorcapture={onImageError} onloadcapture={onImageLoad}>
          {@html body}
        </div>

        {#if detail.entry.tags.length > 0 || detail.entry.labels.length > 0}
          <footer class="rd-article-foot">
            <div class="rd-article-tags">
              {#each detail.entry.tags as tag (tag)}
                <span class="rd-chip">#{tag}</span>
              {/each}
              {#each detail.entry.labels as label (label.id)}
                <button class="rd-chip rd-chip--label" type="button" title="Remove label" onclick={() => void removeLabel(label.name)}>
                  {label.name}
                  <i class="ri-close-line" aria-hidden="true"></i>
                </button>
              {/each}
            </div>
          </footer>
        {/if}
      </article>

      {#if media}
        <section class="rd-player" aria-label="Media">
          {#if mediaIsAudio}
            <audio controls preload="none" src={media.url}>
              <a href={media.url} rel="noopener noreferrer">Download the audio</a>
            </audio>
          {:else}
            <!-- The enclosure comes from the feed, which gives us a URL and a MIME type and nothing
                 else; there is no caption track to point at. -->
            <!-- svelte-ignore a11y_media_has_caption -->
            <video controls preload="none" src={media.url}>
              <a href={media.url} rel="noopener noreferrer">Download the video</a>
            </video>
          {/if}
        </section>
      {/if}
      {/key}
    {/if}
  </div>

  <button
    class="rd-totop"
    class:is-visible={showTop && !media}
    type="button"
    title={t('read.backToTop')}
    onclick={() => scrollEl && scrollToTop(scrollEl)}
  >
    <i class="ri-arrow-up-line" aria-hidden="true"></i>
    <span class="rd-sr">{t('read.backToTop')}</span>
  </button>
</section>
