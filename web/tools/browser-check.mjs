/**
 * Drives the built reader in a real browser.
 *
 * This is the check that the unit tests cannot make: that the markup the CSS is written against
 * actually renders, that clicking a row opens an article, that the keyboard does what the help says,
 * and that scrolling to the end of a page loads the next one.
 *
 *   node tools/browser-check.mjs http://127.0.0.1:8099 reader correct-horse-battery
 */
import { chromium } from 'playwright-core';
import { join } from 'node:path';

const BASE = process.argv[2] ?? 'http://127.0.0.1:8099';
const USER = process.argv[3] ?? 'reader';
const PASSWORD = process.argv[4] ?? 'correct-horse-battery';
const SHOTS = process.env.SHOTS ?? '/tmp/shots';

const failures = [];
const checks = [];

function check(name, ok, detail = '') {
  checks.push({ name, ok, detail });
  if (!ok) failures.push(`${name}${detail ? ` — ${detail}` : ''}`);
}

async function shot(page, name) {
  await page.screenshot({ path: join(SHOTS, `${name}.png`), fullPage: false });
}

const browser = await chromium.launch({
  args: ['--no-sandbox', '--disable-dev-shm-usage'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });

const firstPages = [];
let readWrites = 0;
page.on('request', (req) => {
  const { pathname, searchParams } = new URL(req.url());
  if (pathname === '/api/v1/entries' && !searchParams.has('cursor')) firstPages.push(req.url());
  if (pathname === '/api/v1/entries/read') readWrites++;
});

const consoleErrors = [];
page.on('console', (msg) => {
  if (msg.type() === 'error') consoleErrors.push(msg.text());
});
page.on('pageerror', (err) => consoleErrors.push(String(err)));

try {
  await page.goto(BASE, { waitUntil: 'networkidle' });

  // --- sign in -----------------------------------------------------------
  const hasAuth = await page.locator('.rd-auth').count();
  check('the sign-in screen renders', hasAuth > 0);
  if (hasAuth > 0) {
    await page.locator('input[name="username"], input[type="text"]').first().fill(USER);
    await page.locator('input[type="password"]').first().fill(PASSWORD);
    await page.getByRole('button', { name: 'Show password' }).click();
    check('show password reveals the field', await page.locator('#auth-password').getAttribute('type') === 'text');
    await page.getByRole('button', { name: 'Hide password' }).click();
    check('hide password masks the field', await page.locator('#auth-password').getAttribute('type') === 'password');
    await page.locator('button[type="submit"]').first().click();
    await page.waitForSelector('.rd-app', { timeout: 10000 });
  }
  check('the reader shell mounts after sign-in', (await page.locator('.rd-app').count()) > 0);

  // --- the list ----------------------------------------------------------
  await page.waitForSelector('.rd-items .rd-item', { timeout: 10000 });
  await page.waitForLoadState('networkidle');
  check('sign-in requests the first page once', firstPages.length === 1, firstPages.join(', '));
  firstPages.length = 0;
  await page.reload({ waitUntil: 'networkidle' });
  await page.waitForSelector('.rd-items .rd-item');
  check('restoring a session requests the first page once', firstPages.length === 1, firstPages.join(', '));
  const firstPage = await page.locator('.rd-items .rd-item').count();
  check('the first page of articles renders', firstPage > 0, `${firstPage} rows`);
  // The list is windowed, so the DOM holds the rows beside the scroll position plus overscan
  // rather than a whole page: a handful means the window collapsed, sixty means it did not.
  check('the window is a sane slice of the listing', firstPage >= 8 && firstPage <= 60, `${firstPage} rows`);

  const title = await page.locator('#rd-list-title').textContent();
  check('the list has a heading', (title ?? '').trim().length > 0, JSON.stringify(title));

  const row = page.locator('.rd-items .rd-item').first();
  for (const sel of ['.rd-item-btn', '.rd-item-meta', '.rd-item-feed', 'time', '.rd-item-title']) {
    check(`a row contains ${sel}`, (await row.locator(sel).count()) > 0);
  }
  check(
    'a row is marked read or unread, not neither',
    (await page.locator('.rd-item.is-read, .rd-item.is-unread').count()) === firstPage,
  );
  check('the star button is present', (await row.locator('.rd-star').count()) > 0);
  const unreadDot = await page.locator('.rd-item.is-unread .rd-dot').count();
  check('unread rows carry the dot', unreadDot > 0, `${unreadDot} dotted`);

  const segmentCount = await page.locator('.rd-list-head .rd-segments').count();
  check('the list head has its segment controls', segmentCount >= 2, `${segmentCount} segments`);
  check(
    'the unread badge shows a number',
    (await page.locator('.rd-segment-count').first().textContent() ?? '').trim().length > 0,
  );

  const rowHeight = () => row.evaluate((el) => el.getBoundingClientRect().height);
  const comfortable = await rowHeight();
  const scroller = page.locator('#rd-list-scroll');
  const initialOffset = await scroller.evaluate((el, size) => {
    el.scrollTop = size * 6;
    return el.scrollTop / size;
  }, comfortable);
  await page.locator('.rd-top button[title="Display"]').click();
  await page.locator('.rd-display [data-value="sikisik"]').click();
  const compact = await rowHeight();
  check('compact density reclaims the preview line', compact < comfortable - 16);
  const offset = await scroller.evaluate((el, size) => el.scrollTop / size, compact);
  check('changing density preserves the scroll position', Math.abs(offset - initialOffset) < 0.05);
  await page.locator('.rd-display [data-value="rahat"]').click();
  await page.keyboard.press('Escape');
  check('changing density keeps the same listing', firstPages.length === 1 && await rowHeight() === comfortable);

  await scroller.evaluate((el) => el.scrollTo({ top: 0 }));
  await page.waitForSelector('[data-index="0"] .rd-item');

  // --- infinite scroll ---------------------------------------------------
  // Windowing means the DOM never holds two pages at once, so "the next page loaded" is observed
  // as the rows at the bottom being rows that were not in the window at the top.
  const topWindow = await page.locator('.rd-items .rd-item').evaluateAll((els) => els.map((e) => e.id));
  await page.locator('#rd-list-scroll').evaluate((el) => el.scrollTo({ top: el.scrollHeight }));
  await page.waitForTimeout(1200);
  const bottomWindow = await page.locator('.rd-items .rd-item').evaluateAll((els) => els.map((e) => e.id));
  check(
    'scrolling to the end loads the next page',
    bottomWindow.length > 0 && bottomWindow.every((id) => !topWindow.includes(id)),
    `${topWindow.length} rows at the top, ${bottomWindow.length} at the bottom`,
  );

  // No row may appear twice in a window: the keyset cursor is strict, and a repeat would also
  // break the keyed each that renders the window.
  check(
    'no article appears twice in the window',
    new Set(bottomWindow).size === bottomWindow.length,
    `${bottomWindow.length} rows, ${new Set(bottomWindow).size} unique`,
  );

  // --- opening an article ------------------------------------------------
  await page.locator('#rd-list-scroll').evaluate((el) => el.scrollTo({ top: 0 }));
  await page.waitForTimeout(300);
  const unreadCount = async () => Number(await page.locator('.rd-segment-count').first().textContent());
  const beforeRead = await unreadCount();
  const openedTitle = await page.locator('.rd-items .rd-item .rd-item-title').first().textContent();
  await page.locator('.rd-items .rd-item .rd-item-btn').first().click();
  await page.waitForSelector('.rd-read .rd-article', { timeout: 10000 });

  check('the app switches to reading mode', (await page.locator('.rd-app.is-reading').count()) > 0);
  check('the reading pane renders an article', (await page.locator('.rd-article').count()) === 1);
  for (const sel of ['.rd-read-bar', '.rd-article-head', '.rd-article-feed', '.rd-article-title', '.rd-prose', '#rd-read-scroll']) {
    check(`the reading pane contains ${sel}`, (await page.locator(sel).count()) > 0);
  }
  const articleTitle = await page.locator('.rd-article-title').textContent();
  check(
    'the open article is the one that was clicked',
    (articleTitle ?? '').trim() === (openedTitle ?? '').trim(),
    `${JSON.stringify(openedTitle)} vs ${JSON.stringify(articleTitle)}`,
  );

  const prose = await page.locator('.rd-prose').innerHTML();
  check('the body rendered as HTML, not as escaped text', prose.includes('<'), prose.slice(0, 60));
  check('opening an article marked it read', (await page.locator('.rd-items .rd-item').first().getAttribute('class') ?? '').includes('is-read'));

  // Sanitization: a feed-supplied body must not be able to script the reader.
  // The surface that matters is the feed-supplied body, not the app's own markup.
  const injected = await page.evaluate(() => {
    const prose = document.querySelector('.rd-prose');
    if (!prose) return [];
    return [...prose.querySelectorAll('script, iframe[srcdoc], [onload], [onclick], [onerror], a[href^="javascript:"]')]
      .map((el) => el.outerHTML.slice(0, 80));
  });
  check('no script or inline handler reached the article body', injected.length === 0, injected.join(' | '));
  check(
    'links in the body open safely',
    await page.evaluate(() =>
      [...document.querySelectorAll('.rd-prose a[href]')].every(
        (a) => a.target !== '_blank' || (a.rel ?? '').includes('noopener'),
      ),
    ),
  );
  // Feeds carry width attributes sized for their own page; the column must win.
  check(
    'no image overflows the reading column',
    await page.evaluate(() => {
      const prose = document.querySelector('.rd-prose');
      if (!prose) return true;
      return [...prose.querySelectorAll('img, video')].every((el) => el.clientWidth <= prose.clientWidth);
    }),
  );
  check(
    'list thumbnails stay icon-sized',
    await page.evaluate(() =>
      [...document.querySelectorAll('img.rd-item-media')].every((el) => el.clientWidth <= 24),
    ),
  );

  await shot(page, '01-reading');

  // --- prev/next ---------------------------------------------------------
  const nextBtn = page.locator('.rd-read-bar button[title^="Next"]');
  check('the next button is enabled mid-list', await nextBtn.isEnabled());
  await nextBtn.click();
  await page.waitForTimeout(700);
  const secondTitle = await page.locator('.rd-article-title').textContent();
  check('next moved to the second row', secondTitle === await page.locator('.rd-item-title').nth(1).textContent());

  const prevBtn = page.locator('.rd-read-bar button[title^="Previous"]');
  await prevBtn.click();
  await page.waitForTimeout(700);
  const backTitle = await page.locator('.rd-article-title').textContent();
  check('previous returned to the original article', (backTitle ?? '').trim() === (articleTitle ?? '').trim(),
    `${JSON.stringify(articleTitle)} vs ${JSON.stringify(backTitle)}`);

  check('revisiting a cached article does not mark it read twice', readWrites === 2, String(readWrites));
  // Large counts display as 999+ and cannot be compared numerically.
  if (Number.isFinite(beforeRead)) {
    check('only two unread articles were consumed', await unreadCount() === beforeRead - 2);
    await page.keyboard.press('m');
    await page.waitForFunction((n) => Number(document.querySelector('.rd-segment-count').textContent) === n,
      beforeRead - 1, { timeout: 3000 });
    check('marking unread restores the count and changes the action',
      await page.locator('.rd-read-bar button[title="Mark as read (m)"]').isVisible());
    await page.keyboard.press('m');
  }

  // --- keyboard ----------------------------------------------------------
  // On a wide viewport the list stays beside the article, so the reference reader hides `.rd-back`
  // there: "back" is the list itself, or Escape. The button only appears once the panes stack.
  check('the back button is hidden on a wide viewport', !(await page.locator('.rd-read-bar .rd-back').isVisible()));

  await page.setViewportSize({ width: 800, height: 900 });
  await page.waitForTimeout(300);
  // The drawer starts closed at this width; a transformed-off-screen element still has a bounding
  // box, so "visible" is the wrong question — its position is the right one.
  const drawerBox = await page.locator('#rd-nav').boundingBox();
  check(
    'the drawer stays closed until asked',
    drawerBox === null || drawerBox.x + drawerBox.width <= 1,
    JSON.stringify(drawerBox),
  );
  check('the back button appears once the panes stack', await page.locator('.rd-read-bar .rd-back').isVisible());
  await page.locator('.rd-read-bar .rd-back').click();
  await page.waitForTimeout(500);
  check('back returns to the list', (await page.locator('.rd-app.is-reading').count()) === 0);
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.waitForTimeout(300);

  await page.keyboard.press('j');
  await page.waitForTimeout(900);
  check('j opens the next article', (await page.locator('.rd-read .rd-article').count()) === 1);
  // Asserted as a toggle, not as "ends up starred": the scratch database this runs against may
  // already carry a star on whichever article `j` landed on, and un-starring it is equally correct.
  const star = page.locator('.rd-read-bar button[title="Star (s)"]');
  const starredBefore = (await star.getAttribute('aria-pressed')) === 'true';
  await page.keyboard.press('s');
  await page.waitForTimeout(500);
  check(
    's toggles the open article’s star',
    (await star.getAttribute('aria-pressed')) === String(!starredBefore),
    `${starredBefore} → ${await star.getAttribute('aria-pressed')}`,
  );
  await page.keyboard.press('m');
  await page.waitForTimeout(500);
  await page.keyboard.press('Escape');
  await page.waitForTimeout(500);
  check('Escape closes the article', (await page.locator('.rd-app.is-reading').count()) === 0);

  await page.keyboard.press('u');
  await page.waitForTimeout(1200);
  const allRows = await page.locator('.rd-items .rd-item').count();
  check('u switches to All and shows read articles too', allRows > 0, `${allRows} rows`);
  const allRead = await page.locator('.rd-item.is-read').count();
  check('the All view actually contains read articles', allRead > 0, `${allRead} read`);
  await page.keyboard.press('u');
  await page.waitForTimeout(1200);

  // --- text size ---------------------------------------------------------
  // `+` is Shift+= on most layouts, which is exactly the case a blanket "no Shift" guard deletes.
  const proseSize = () =>
    page.evaluate(() => document.documentElement.style.getPropertyValue('--rd-prose-size').trim());
  const sizeBefore = await proseSize();
  await page.keyboard.press('+');
  await page.waitForTimeout(300);
  const sizeUp = await proseSize();
  check('+ enlarges the prose', sizeUp !== sizeBefore && sizeUp !== '', `${sizeBefore || '(default)'} → ${sizeUp}`);
  await page.keyboard.press('-');
  await page.waitForTimeout(300);
  check('- shrinks it back', (await proseSize()) === sizeBefore, `${sizeUp} → ${await proseSize()}`);
  // The same key as a real layout produces it: Shift held, since `+` is Shift+= everywhere but the
  // numpad. Both event shapes have to reach the binding.
  await page.keyboard.press('Shift+Equal');
  await page.waitForTimeout(300);
  check('the shifted + from a real layout also enlarges', (await proseSize()) === sizeUp, `${await proseSize()}`);
  await page.keyboard.press('-');
  await page.waitForTimeout(300);

  // Shift+A must reach the mark-all dialog: the shifted letter arrives as `A`, which an
  // uppercase-comparing matcher silently dropped.
  await page.keyboard.press('Shift+A');
  await page.waitForSelector('#rd-markall-dialog[open]', { timeout: 5000 });
  check('Shift+A opens the mark-all dialog', true);
  await page.locator('#rd-markall-dialog .rd-dialog-actions button').first().click();
  await page.waitForTimeout(400);
  check('the mark-all dialog cancels', (await page.locator('#rd-markall-dialog[open]').count()) === 0);

  // --- sorting -----------------------------------------------------------
  await page.locator('.rd-list-head .rd-segments [aria-label="Sort"] button', { hasText: 'Title' }).click();
  await page.waitForSelector('.rd-items .rd-item', { timeout: 10000 });
  await page.waitForTimeout(600);
  const titles = await page.locator('.rd-items .rd-item .rd-item-title').evaluateAll((els) =>
    els.map((e) => (e.textContent ?? '').trim()),
  );
  // Plain `.sort()`, not `localeCompare`: the list is ordered by SQLite's BINARY collation, which
  // compares code points, so "École" sorts after every ASCII title. `localeCompare` would fold the
  // accent and expect it among the E's — a different ordering from the one the server implements,
  // and the same one PHP FreshRSS on SQLite produces.
  const sorted = [...titles].sort();
  check('sorting by title actually sorts', JSON.stringify(titles) === JSON.stringify(sorted), titles.slice(0, 3).join(' | '));

  await page.locator('.rd-list-head .rd-segments [aria-label="Sort"] button', { hasText: 'Newest' }).click();
  await page.waitForTimeout(900);

  // --- search ------------------------------------------------------------
  await page.keyboard.press('/');
  await page.waitForTimeout(300);
  const searchBox = page.locator('#rd-search');
  check('/ focuses the search box', await searchBox.evaluate((el) => el === document.activeElement).catch(() => false));
  await searchBox.fill('intitle:rust');
  await searchBox.press('Enter');
  await page.waitForSelector('.rd-items .rd-item, .rd-list-empty', { timeout: 10000 });
  await page.waitForTimeout(800);
  const searchTitles = await page.locator('.rd-items .rd-item .rd-item-title').allTextContents();
  check(
    'a search narrows the list to matching titles',
    searchTitles.length === 0 || searchTitles.every((t) => /rust/i.test(t)),
    searchTitles.slice(0, 3).join(' | '),
  );
  check('the heading reflects the search', (await page.locator('#rd-list-title').textContent() ?? '').includes('rust'));
  await shot(page, '02-search');

  await searchBox.fill('');
  await searchBox.press('Enter');
  await page.waitForTimeout(900);

  // --- mark all read -----------------------------------------------------
  await page.locator('.rd-list-head button', { hasText: 'Mark all as read' }).click();
  // The button asks for confirmation first; the dialog names the scope and the count.
  await page.waitForSelector('#rd-markall-dialog[open]', { timeout: 5000 });
  check('the mark-all button asks for confirmation', (await page.locator('#rd-markall-title').textContent() ?? '').includes('?'));
  await page.locator('#rd-markall-dialog button[type="submit"]').click();
  await page.waitForTimeout(1500);
  const unreadLeft = await page.locator('.rd-item.is-unread').count();
  check('mark-all-read clears the unread list', unreadLeft === 0, `${unreadLeft} still unread`);
  const badge = (await page.locator('.rd-segment-count').first().textContent() ?? '').trim();
  check('the unread badge dropped to zero', badge === '0' || badge === '', JSON.stringify(badge));

  // --- sidebar -----------------------------------------------------------
  const navLinks = await page.locator('#rd-nav .rd-tree a, #rd-nav .rd-tree button').count();
  check('the sidebar lists folders and feeds', navLinks > 0, `${navLinks} rows`);

  await page.keyboard.press('b');
  await page.waitForTimeout(500);
  const navHidden = await page.locator('html').evaluate((el) => el.getAttribute('data-rd-nav'));
  check('b docks the sidebar', navHidden !== null, `data-rd-nav=${navHidden}`);
  await page.keyboard.press('b');
  await page.waitForTimeout(400);

  await shot(page, '03-list');

  // --- themes ------------------------------------------------------------
  for (const theme of ['sepya', 'gece', 'kanagawa', 'kagit']) {
    await page.evaluate((t) => {
      document.documentElement.setAttribute('data-theme', t);
      document.documentElement.setAttribute('data-bs-theme', t === 'gece' || t === 'kanagawa' ? 'dark' : 'light');
    }, theme);
    await page.waitForTimeout(200);
    const bg = await page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--fd-bg').trim());
    check(`the ${theme} theme defines --fd-bg`, bg.length > 0, bg);
    await shot(page, `04-theme-${theme}`);
  }
} catch (err) {
  failures.push(`threw: ${err instanceof Error ? err.message : String(err)}`);
  await shot(page, 'error').catch(() => {});
} finally {
  await browser.close();
}

  // --- mobile ------------------------------------------------------------------
// A phone gets the drawer, not the docked sidebar: it must start closed over the list, open on
// demand, and the reading toolbar must stay pinned to the top of the pane however short the
// article is. Its own browser, because the desktop pass closes theirs in a `finally`.
{
  const browser = await chromium.launch({
    args: ['--no-sandbox', '--disable-dev-shm-usage'],
  });
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
  page.on('console', (m) => {
    if (m.type() === 'error') consoleErrors.push(m.text());
  });
  try {
    // A dock hidden on desktop should not prevent the phone drawer from opening.
    await page.addInitScript(() => {
      localStorage.setItem('feeddi-reader-nav', 'kapali');
      localStorage.setItem('feeddi-reader-focus', 'acik');
    });
    await page.goto(BASE, { waitUntil: 'networkidle' });
    await page.locator('input[name="username"], input[type="text"]').first().fill(USER);
    await page.locator('input[type="password"]').first().fill(PASSWORD);
    await page.locator('button[type="submit"]').first().click();
    await page.waitForSelector('.rd-items .rd-item, .rd-list-empty', { timeout: 15000 });
    // The desktop pass above marks everything read; the phone session inherits that state.
    await page.locator('.rd-segments button', { hasText: 'All' }).first().click();
    await page.waitForSelector('.rd-items .rd-item', { timeout: 15000 });
    await page.waitForTimeout(600);

const navBox = await page.locator('#rd-nav').boundingBox();
check('the mobile drawer starts closed', navBox === null || navBox.x + navBox.width <= 1, JSON.stringify(navBox));
await page.locator('.rd-items .rd-item').first().click({ timeout: 5000 });
await page.waitForSelector('.rd-read .rd-article', { timeout: 10000 });
check('the list is tappable with the drawer closed', true);

const barBox = await page.locator('.rd-read-bar').boundingBox();
check(
  'the reading toolbar stays at the top on a phone',
  barBox !== null && barBox.y < 60 && barBox.width === 390,
  JSON.stringify(barBox),
);

await page.locator('.rd-nav-toggle').click();
await page.waitForTimeout(500);
const openBox = await page.locator('#rd-nav').boundingBox();
check('the menu button opens the drawer', openBox !== null && openBox.x >= 0, JSON.stringify(openBox));
await page.locator('.rd-tree-link').first().click();
await page.waitForTimeout(700);
const closedBox = await page.locator('#rd-nav').boundingBox();
check('choosing a destination closes the drawer', closedBox === null || closedBox.x + closedBox.width <= 1, JSON.stringify(closedBox));

// No heading may sit underneath the image that follows it, at any width.
const overlaps = await page.evaluate(() => {
  const bad = [];
  for (const h of document.querySelectorAll('.rd-prose h1, .rd-prose h2, .rd-prose h3, .rd-prose h4')) {
    const next = h.nextElementSibling;
    const img = next && (next.tagName === 'IMG' ? next : next.querySelector ? next.querySelector('img') : null);
    if (!img) continue;
    const gap = img.getBoundingClientRect().top - h.getBoundingClientRect().bottom;
    if (gap < 0) bad.push(`${h.textContent.slice(0, 20)}: ${Math.round(gap)}px`);
  }
  return bad;
});
check('no image overlaps the heading above it', overlaps.length === 0, overlaps.join(' | '));

    await page.setViewportSize({ width: 1440, height: 900 });
  } catch (err) {
    failures.push(`threw: ${err instanceof Error ? err.message : String(err)}`);
  } finally {
    await browser.close();
  }
}

const passed = checks.filter((c) => c.ok).length;
console.log(`\n${passed}/${checks.length} checks passed`);
for (const c of checks) {
  if (!c.ok) console.log(`  FAIL  ${c.name}${c.detail ? ` — ${c.detail}` : ''}`);
}
// A throw mid-run is not a check, so it would otherwise be invisible: the summary would read
// "32/32 passed" while half the script never ran.
for (const f of failures) {
  if (f.startsWith('threw:')) console.log(`  THREW ${f}`);
}
// The pre-login `GET /me` is expected to 401; that is how the client finds out it is signed out.
const real = consoleErrors.filter((e) => !/favicon|404|401 \(Unauthorized\)/i.test(e));
if (real.length > 0) {
  console.log(`\n${real.length} console error(s):`);
  for (const e of real.slice(0, 10)) console.log(`  ${e}`);
}
if (failures.length > 0 || real.length > 0) process.exit(1);
console.log('\nNo console errors.');
