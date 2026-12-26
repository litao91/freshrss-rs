/**
 * Use a scratch account seeded with scripts/seed-demo.sql. Opening rows marks them read.
 * node web/tools/navigation-check.mjs http://127.0.0.1:8099 reader correct-horse-battery
 */
import assert from 'node:assert/strict';
import { chromium } from 'playwright-core';
import { join } from 'node:path';

const [, , base = 'http://127.0.0.1:8099', user = 'reader', password = 'correct-horse-battery'] = process.argv;
const browser = await chromium.launch({ args: ['--no-sandbox', '--disable-dev-shm-usage'] });
const page = await browser.newPage({ viewport: { width: 1280, height: 800 }, reducedMotion: 'reduce' });
page.setDefaultTimeout(10000);
const errors = [];
const pages = [];
const details = [];
page.on('pageerror', (err) => errors.push(err.message));
page.on('request', (request) => {
  const url = new URL(request.url());
  if (url.pathname === '/api/v1/entries') pages.push(url.searchParams);
  if (/\/entries\/\d+$/.test(url.pathname)) details.push(url.searchParams);
});
const input = page.locator('#rd-search');
const menu = page.locator('#rd-search-suggest');
const title = page.locator('#rd-list-title');
const loaded = () => page.waitForSelector('.rd-list:not(.is-reloading) .rd-item');
const shot = async (name) => {
  if (process.env.SHOTS) await page.screenshot({ path: join(process.env.SHOTS, name + '.png') });
};

try {
  await page.goto(base);
  await page.fill('#auth-username', user);
  await page.fill('#auth-password', password);
  await page.click('button[type=submit]');
  await loaded();
  await input.fill('cafe');
  await menu.getByText('Café News', { exact: true }).waitFor();
  assert.equal(pages.length, 1, 'matching a subscription is local');
  await shot('quick-search');
  await input.press('ArrowDown');
  await page.keyboard.press('Enter');
  await page.waitForURL('**/?feed=2');
  await loaded();
  assert.equal(await title.innerText(), 'Café News');
  assert.equal(await input.inputValue(), '');
  await input.fill('draft');
  await page.click('.rd-search-clear');
  assert.equal(await title.innerText(), 'Café News');
  assert.equal(pages.length, 2, 'clearing a draft keeps the listing');

  await input.fill('cafe');
  await menu.waitFor();
  await input.press('Enter');
  await page.waitForURL('**/?search=cafe');
  await loaded();
  assert.equal(pages.at(-1).get('search'), 'cafe');
  await page.goBack();
  await loaded();
  assert.equal(await input.inputValue(), '');
  await page.goForward();
  await loaded();
  assert.equal(await input.inputValue(), 'cafe');

  await page.setViewportSize({ width: 375, height: 750 });
  await input.fill('engin');
  await menu.getByText('Engineering', { exact: true }).waitFor();
  await shot('mobile-quick-search');
  await menu.getByText('Engineering', { exact: true }).click();
  await loaded();
  assert.equal(await title.innerText(), 'Engineering');
  await input.fill('important');
  await menu.getByText('important', { exact: true }).waitFor();
  await input.press('Escape');
  await menu.waitFor({ state: 'hidden' });
  await input.press('Escape');
  assert.equal(await input.inputValue(), '');
  console.log('PASS local suggestions, article search, keyboard, history and mobile navigation');

  const picker = page.locator('.rd-sort-picker select');
  await picker.waitFor();
  assert.equal(await page.locator('.rd-sort').isVisible(), false);
  for (const [sort, order] of [['title', 'desc'], ['title', 'asc'], ['id', 'desc']]) {
    const before = pages.length;
    await picker.selectOption(sort + '-' + order);
    await loaded();
    assert.equal(pages.length, before + 1, 'choosing a sort and order reloads once');
    assert.equal(pages.at(-1).get('sort'), sort);
    assert.equal(pages.at(-1).get('order'), order);
  }
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.locator('.rd-sort').waitFor();
  assert.equal(await picker.isVisible(), false);
  console.log('PASS responsive sort and order controls');
  await page.locator('.rd-tree-link').first().click();
  await loaded();
  await page.locator('.rd-list-end button').click();
  await page.locator('.rd-list-end .rd-hint').waitFor();
  assert.equal(pages.at(-1).get('include_unread'), 'false');

  // Keep the prefetched second row pending while pressing Next twice.
  const rows = page.locator('.rd-item');
  const second = (await rows.nth(1).getAttribute('id')).slice('rd-item-'.length);
  const titles = await page.locator('.rd-item-title').allTextContents();
  const held = Promise.withResolvers();
  const full = Promise.withResolvers();
  await page.route('**/entries/' + second + '?*', async (route) => {
    await held.promise;
    await route.continue();
  });
  await page.route('**/fulltext', async (route) => {
    await full.promise;
    await route.fulfill({ json: { content_html: '<p>Previous article body</p>' } });
  });
  await rows.first().locator('.rd-item-btn').click();
  await page.locator('.rd-prose').waitFor();
  const next = page.locator('button[title="Next (j)"]');
  const nextPosition = await next.boundingBox();
  const started = page.waitForRequest('**/fulltext');
  await page.click('.rd-fulltext-btn');
  await started;
  await page.keyboard.press('j');
  await page.locator('.rd-skeleton-article').waitFor();
  assert.deepEqual(await next.boundingBox(), nextPosition, 'Next stays in place during loading');
  assert.equal(await page.locator('.rd-article-title').textContent(), titles[1]);
  assert.equal(await page.locator('.rd-prose').count(), 0);
  await page.keyboard.press('j');
  await page.locator('.rd-prose').waitFor();
  held.resolve();
  full.resolve();
  await page.waitForLoadState('networkidle');
  assert.equal((await page.locator('.rd-article-title').textContent()).trim(), titles[2]);
  assert.doesNotMatch(await page.locator('.rd-prose').innerText(), /Previous article body/);

  // The fourth row has finished prefetching. Its full text should survive a round trip.
  await page.unroute('**/fulltext');
  let fetches = 0;
  await page.route('**/fulltext', (route) => {
    fetches++;
    return route.fulfill({ json: { content_html: '<p>Cached full text</p>' } });
  });
  for (let visit = 0; visit < 2; visit++) {
    await page.keyboard.press('j');
    await page.locator('.rd-article-title', { hasText: titles[3] }).waitFor();
    await page.click('.rd-fulltext-btn');
    await page.locator('.rd-prose', { hasText: 'Cached full text' }).waitFor();
    await page.keyboard.press('k');
    await page.locator('.rd-article-title', { hasText: titles[2] }).waitFor();
  }
  assert.equal(fetches, 1, 'revisiting a prefetched article reuses full text');
  assert(details.length >= 3 && details.every((p) => p.get('include_neighbors') === 'false'));
  console.log('PASS continuation counts, fast navigation and stale full-text responses');

  await page.setViewportSize({ width: 320, height: 680 });
  const more = page.locator('.rd-read-more');
  await more.waitFor();
  const share = page.locator('.rd-share-btn');
  assert.equal(await share.isVisible(), false);
  const bar = await page.locator('.rd-read-bar').boundingBox();
  assert(bar.height < 60, 'primary actions fit on one line');
  await more.click();
  assert.equal(await share.isVisible(), true);
  assert.equal(await more.getAttribute('aria-expanded'), 'true');
  await next.click();
  assert.equal(await share.isVisible(), false, 'navigating collapses the extra actions');
  assert.deepEqual(errors, []);
  console.log('PASS narrow reading toolbar and extra actions');
} finally {
  await browser.close();
}
