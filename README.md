# freshrss-rs

A self-hosted, multi-user web RSS reader. The backend is a Rust port of
[FreshRSS](https://github.com/FreshRSS/FreshRSS) on `axum` + Turso (an embedded, SQLite-compatible engine); the frontend reproduces the
[Feeddi](https://feeddi.com) reader UI.

## Quick start

```sh
# 1. Build the SPA into static/
npm --prefix web install
npm --prefix web run build

# 2. Build and run the server (creates and migrates data/freshrss.sqlite; a database written
#    by an older sqlx build opens in place and adopts its migration bookkeeping)
cargo run -- serve
# → http://127.0.0.1:8080

# 3. Create the first account. Registration is closed by default, so the web UI
#    offers no sign-up form until the operator opens it (see Accounts below).
cargo run -- create-user alice --admin
```

For frontend development with hot reload, run the server and Vite side by side:

```sh
cargo run -- serve                 # API on :8080
npm --prefix web run dev           # UI on :5173, proxies /api to :8080
```

In debug builds the server reads `static/` from disk on every request, so a `npm run build`
shows up without recompiling. In release builds `static/` is embedded into the binary by
`rust-embed`, so build the SPA **before** `cargo build --release` to get a single-file deploy.

Other subcommands: `freshrss-rs migrate` (apply schema migrations and exit),
`freshrss-rs create-user` (add an account from the shell), `freshrss-rs refresh` (refresh due feeds
now), `freshrss-rs parse <url|file>` (run one feed through the parser and print what came out).

The reader ships a subset of Remix Icon. After adding an icon, use its full `ri-*` class
name in a Svelte or TypeScript file and run `python3 tools/gen-icons.py` with `fonttools` and
`brotli` installed. Include the regenerated `web/src/icons.css` and `web/src/icons.woff2` in the change.
Normal builds use the checked-in subset.

## Configuration

Copy `config.example.toml` to `config.toml`, or point `FRESHRSS_CONFIG` at a file. Every key can
also be set through an environment variable named `FRESHRSS_<SECTION>_<KEY>`, for example
`FRESHRSS_SERVER_BIND=0.0.0.0:8080`.

The session secret defaults to a placeholder. The server refuses to start with it unless
`session.allow_insecure_secret = true`, which is set in the shipped defaults for development only.

## Accounts

```sh
freshrss-rs create-user alice --admin            # password read from stdin
freshrss-rs create-user bob --password '…'       # or passed, at the cost of a shell history entry
```

Whether the web UI offers a sign-up form at all is `[registration] mode`:

| mode            | behaviour                                                            |
| --------------- | -------------------------------------------------------------------- |
| `closed`        | no web registration; accounts are created by `create-user` only (the default) |
| `first-user-only` | registration closes once the first account exists                   |
| `open`          | anyone may register                                                   |

With `closed` the login page hides the sign-up form and says registration is closed, and
`POST /api/v1/auth/register` answers `403 registration_closed` regardless — the page only spares a
visitor the round trip. `create-user` ignores the policy by design: it is how a closed server gains
its second account. Unless `registration.first_user_is_admin = false`, the first account on a fresh
database becomes its administrator. A server that starts with no accounts and a closed policy logs
a line saying so, rather than leaving the operator to wonder why the login page has no sign-up.

## WeChat Official Accounts

WeChat publishes no feed an outside reader can fetch: official-account pages sit behind a logged-in
session and an anti-bot check. The working setup is two pieces — a bridge that holds the WeChat
session and crawls the accounts, and this reader subscribing to the bridge's output.
[we-mp-rss](https://github.com/rachelos/we-mp-rss) (WeRSS, MIT) is the reference bridge: it logs in
to the official-account platform, crawls each account on a schedule, and serves plain RSS 2.0 at

```
http://<we-mp-rss host>:8001/feed/<account-id>.rss     # one account
http://<we-mp-rss host>:8001/feed/all.rss              # everything it crawls
```

Those addresses need no key or user agent, so they subscribe here like any other feed. Pasting a
`mp.weixin.qq.com` address into the add dialog is answered with this guidance rather than a fetch
that could only end at the verification wall.

The bridge's output is deliberately tolerated in all its off-spec corners — a stray per-item `<id>`,
`guid` equal to the link, `content:encoded` escaped instead of CDATA-wrapped, cover images as
zero-length `<enclosure>`s, and `+0800` on every date; `fixtures/feeds/rss2-werss` pins each of
them. It sends no ETag or Last-Modified, so refreshes are plain GETs and change detection falls
back to the body fingerprint, which is exactly what makes a second refresh of an unchanged account
free. Poll no faster than the bridge crawls: regenerating its RSS per request is its own work, not
yours.

## Client apps: the Google Reader and Fever APIs

Besides its own JSON API, the server speaks the two protocols FreshRSS speaks, so existing RSS
clients can point at it unchanged:

| Client setting | Value |
| --- | --- |
| Google Reader API URL | `https://<host>/api/greader.php` |
| Fever API URL | `https://<host>/api/fever.php` |
| Username | your username |
| Password | the **API password**, not the web password |

The API password is separate on purpose — it travels to third-party apps and derives two
non-expiring credentials (the Google Reader token and the Fever key), so it can be rotated without
touching your login:

```sh
freshrss-rs set-api-password alice            # reads the password from stdin
curl -X PUT -H 'content-type: application/json' \
     -d '{"password":"…"}' /api/v1/me/api-password   # or through your web session
```

Behaviour follows the PHP implementation, including the corners clients rely on: continuation
tokens are inclusive decimal microsecond ids, `stream/items/ids` answers decimal where
`stream/contents` answers hex tag URIs, an empty or `x` action token is accepted (FeedMe and Reeder
send exactly that), `output=json` is mandatory on `tag/list`, `subscription/list` and
`unread-count` because no XML output ever existed, and Fever answers a wrong key with HTTP 200 and
`auth: 0`. One upstream bug is deliberately not reproduced: FreshRSS served disabled accounts
through Fever when their key file existed; here a disabled account is refused. `[api] enabled =
false` turns both endpoints off with 503.

## Article images

Article bodies and list thumbnails load their images through
`GET /api/v1/media?url=<image>&via=<article>`, not straight from the publisher's CDN. Image hosts
police the `Referer` header in both directions — some refuse every referer but their own site's,
others refuse foreign referers outright — and the only referer a page served from this reader can
give is the reader's own origin, which all of them reject. The proxy replays the article's address
as referer instead, which is what those hosts actually check, and answers with a week of cache so a
re-read costs nothing. It needs a session (an image proxy anyone may use is an open proxy), obeys
the same SSRF guard as feed fetches, refuses anything whose answer is not an `image/*`, and is
metered at twenty times the ceiling the other outbound fetches get: a page of article images arrives
all at once, so a limit that suits one refresh at a time blanks the thirty-first picture of an
ordinary read.

An image fetched once is kept on the server — `[media] cache_dir`, pruned oldest-first at
`[media] max_mb` — and served from there from then on. That week of browser cache is otherwise the
only copy standing between the reader and a third-party host, and when it is gone (a new profile, an
eviction, a hard reload) a host that is slow, rate-limiting or briefly down becomes a broken image
on an article that displayed fine last week. Article images do not change in place: a publisher who
edits an article replaces its body, not the bytes behind an old `<img>`, so a copy fetched once
stays correct. A first fetch that is refused is retried once before it is reported, and only an
answer that passed the `image/*` check is stored — a refusal is never cached, so a host that comes
back is asked again.

## Layout

```
crates/
  freshrss-search/   BooleanSearch query language: lexer → parser → AST → {SQL, matcher}
  freshrss-feed/     RSS/Atom/JSON Feed parsing, sanitization, GUID/hash identity, discovery, OPML
  freshrss-server/   domain types, database DAOs (turso), services, axum API, CLI, refresh scheduler
web/                 Svelte 5 + TypeScript SPA (Vite → ../static), overlays from svelte-widgets
fixtures/            offline feed/HTML/OPML samples used by the tests
tools/               maintenance scripts
```

Dependency direction is one-way: `server → {feed, search}`, and neither `feed` nor `search`
depends on the other or on axum/tokio, so both are testable from fixtures with no IO.

## Ported behaviour

The following are deliberate ports of FreshRSS semantics rather than inventions:

- Entry identity — a feed-derived `guid` plus an MD5 `hash` over link/title/authors/content/tags
  used to detect upstream edits. The `hash` excludes the publication date on purpose.
- Entry `id` — a microsecond-scale, time-ordered integer, which is what makes `date:` searches and
  keyset pagination work.
- Listing scopes (`a`/`A`/`Z`/`i`/`s`/`S`/`c`/`f`/`t`/`T`/`ST`) and the entry state bitmask.
- The BooleanSearch grammar: `intitle:`, `intext:`, `author:`, `inurl:`, `#tag`, `f:`, `c:`, `L:`,
  `labels:`, `date:`, `pubdate:`, `mdate:`, `userdate:`, `S:`/`search:`, quoted phrases,
  `/regex/im`, `!`/`-` negation, `OR`, and parentheses.
- The refresh pipeline: conditional GET, unchanged-body detection, insert/update/lastSeen
  reconciliation, retention (`keep_period`, `keep_max`, `keep_min`, `keep_favourites`,
  `keep_labels`, `keep_unreads`), and filter actions (`read`, `star`, `label`).
- Full-text extraction: `pathEntries` and `path_entries_filter`, including the
  `<meta http-equiv="refresh">` hop and the `content_action` prepend/append/replace modes.

The API is guarded by a cross-origin check on mutations (a present `Origin` that is not the
`Host` is refused) and a per-session, per-minute limit on the endpoints that cost money: logins,
discovery, single-feed refreshes, whole-tree refreshes and the image proxy — the last at twenty
times the others' ceiling, since one page of articles asks for its images all at once. Refreshes run
as jobs — `POST /api/v1/refresh` answers `202` with an id the client polls — because a fetch can
outlast any timeout a browser or proxy would tolerate.

Divergences from FreshRSS, and why, are documented in the plan and in the module docs. The three
that matter most:

1. **Clean UTF-8 at rest.** FreshRSS stores text columns HTML-encoded and re-encodes every search
   term to match. We store plain text, which removes that whole dance and makes search work on the
   text users actually see. Consequence: a PHP FreshRSS database cannot be attached directly.
2. **One shared database file.** FreshRSS gives each user their own file. Sharing one database
   means entry ids must come from a global allocator rather than FreshRSS's
   `MAX(id) - COUNT(*)` renumbering, which would collide across users.
3. **Folded columns instead of `LIKE`.** SQLite's `LIKE` is ASCII-case-insensitive only, and the
   database driver cannot register a function that could do better. So every searchable column
   carries an accent-folded copy written at ingest (`title_folded`, `tags_folded`, …), searches
   compare folded to folded with `instr()`, and the in-memory matcher folds with the same function —
   so listing queries and filter actions cannot disagree, a bug FreshRSS itself has. A
   `fold_version` key re-runs the backfill if the fold ever changes.
4. **No `/regex/` in a listing.** SQLite has no regex operator without a user-defined function, so a
   regex in a search box is a `400` that names the pattern. Filter actions still evaluate regexes,
   because they run in Rust over the parsed feed rather than in SQL. The two backends differ only in
   a loud refusal against an answer, never in two answers.

## Tests

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
npm --prefix web run check
node web/tools/browser-check.mjs http://127.0.0.1:8080 <user> <password>
node web/tools/mark-from-check.mjs http://127.0.0.1:8080 <user> <password>
node web/tools/page-boundary-check.mjs http://127.0.0.1:8080 <user> <password>
node web/tools/navigation-check.mjs http://127.0.0.1:8080 <user> <password>
```

Tests are offline: feed parsing runs against `fixtures/`, and HTTP behaviour is exercised through
the `Fetcher` trait rather than the network.

The first browser command drives the built reader in a real Chromium: sign-in, the first page,
windowed scrolling with a no-duplicate-rows assertion, opening an article, `j k s m u b / Escape`,
sorting, searching, mark-all-read and all four themes. It checks for duplicate requests, verifies
the unread count through cached navigation and fails on console errors. Run it against a scratch
database with a user and articles from `scripts/seed-demo.sql`. The second command checks the anchored
mark-read gestures — the two shortcuts, the toolbar and right-click menus and the reading pane's
buttons — including that a mark reaches articles outside the rendered window, which is the whole
reason the anchor is resolved server-side: 35 checks. The third holds a listing's second page in
flight and reads across the boundary: `Next` stays live on the last row that has arrived, waits for
the page the list has usually already asked for, and lands the reader in the list with the row
highlighted rather than off the edge of it — and it does go dead at the true end, which is the other
half of the same question: 10 checks.

Run the fourth command on a fresh copy of the demo data. It checks desktop and mobile search,
browser history, pagination and rapid navigation with delayed responses. It also checks that
returning to a prefetched article reuses its full text.

## Deploying

The release binary embeds the built SPA, so a deployment is one file plus one config:

```sh
npm --prefix web run build          # before the release build, so rust-embed picks it up
cargo build --release
install -m 755 target/release/freshrss-rs /usr/local/bin/
install -m 644 config.toml /etc/freshrss-rs/config.toml
install -m 644 deploy/freshrss-rs.service /etc/systemd/system/
systemd-tmpfiles --create   # or: useradd --system --create-home freshrss
systemctl enable --now freshrss-rs
```

`deploy/freshrss-rs.service` runs the server as its own user with `ProtectSystem=strict` and keeps
state in `/var/lib/freshrss`; point `database.path` there in the config it reads.

Or as a container — the image builds the SPA in a node stage and embeds it in the binary stage:

```sh
docker build -t freshrss-rs .
docker run -d --name freshrss-rs -p 8080:8080 \
  -v freshrss-data:/data -v ./config.toml:/etc/freshrss-rs/config.toml:ro \
  freshrss-rs
```

`/data` holds the database and the favicon cache; every setting can also come from the
environment as `FRESHRSS_<SECTION>_<KEY>`, which is how the image redirects the database into the
volume without editing the config. Create the first account with
`docker exec -it freshrss-rs freshrss-rs create-user <name> --admin`.

## License

AGPL-3.0-or-later, matching FreshRSS, from which this is derived. See [LICENSE](LICENSE).

The reader UI's colour tokens, typography and markup conventions are reproduced from Feeddi.
The bundled fonts are Literata and Atkinson Hyperlegible Next; icons are
[Remixicon](https://remixicon.com) 4.5.0 (Apache-2.0).

Overlays and chores come from [svelte-widgets](https://github.com/janosh/svelte-widgets) (MIT):
the menus, popovers, dialogs, toast queue, windowed list, segmented controls, keyboard map, copy
button and import drop zone. The library themes itself through CSS custom properties read inside
its own scoped styles, so `web/src/app.css` maps them onto the tokens above at `:root` instead of
adopting the library's theme or icon set — and a handful of its defaults are overridden at higher
specificity, because a scoped `tag.svelte-<hash>` rule outranks any single class of ours. What
stays hand-rolled is what the library's primitives would make worse: the sidebar is real
`<a href>` rows, so middle-click, open-in-new-tab and the status bar keep working, and search stays
a box in the top bar rather than a command palette.

Press `/` to focus search. Typing suggests matching feeds, folders and labels from the
subscriptions already loaded in the browser. Use ↓ and Enter to jump to a suggestion, or press
Enter in the search box to search articles.
