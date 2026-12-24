# Brickle's privacy rules

These are commitments, not settings. A change that breaks one of them is a bug.
Where a rule can be checked automatically, the test that enforces it is listed.

## 1. No telemetry

Brickle never sends information about you, your browsing or your use of the browser to
anyone. That means no analytics, crash reports, usage statistics, "phone home" checks, update
pings, experiments or A/B tests. There is no account and no sync.

## 2. No network requests you didn't ask for

Brickle connects to the network only when **you** load a page (typing an address, clicking a
link, reloading, going back or forward) and for that page's own resources, or when you run
`brickle filters update` (filter lists, and the certificate revocation data described in rule 5). It doesn't prefetch or preconnect, it doesn't update anything in the
background, and it makes no requests at startup.

A page can send you on to another address with `<meta http-equiv="refresh">` (DuckDuckGo does,
to its no-JavaScript version, when scripts are off). Brickle treats that like a server's
redirect: it goes there right away, through the same checks as a link, and at most five times
in a row. A refresh without an address, which would only reload the page over and over, is
ignored.

Looking up a site's address (DNS) is part of loading it. Brickle does it with **DNS over
HTTPS**, so your network and ISP can't see or change which sites you look up: by default it asks
Cloudflare (Firefox's default resolver), reached at a fixed address so finding it needs no plain
DNS. `brickle dns` shows the choices (Cloudflare, Wikimedia DNS, AdGuard) and picks one;
`brickle dns system` goes back to your system's resolver. If the resolver can't be reached, the
page doesn't load: Brickle never falls back to plain-text DNS on its own. Local names
(`localhost`, `*.local`, …) always use your system's resolver, and through a proxy the proxy
looks names up.

What you type in the address bar goes nowhere until you press Enter: there are no suggestions.
If it isn't an address (it has spaces, or is a single word with no dot), Enter searches for it on
[DuckDuckGo's HTML version](https://html.duckduckgo.com/html/), which works without JavaScript.
That search is an ordinary page load, with all the rules here applied.

What you type into a page's form is only sent when you submit the form (pressing Enter in a field,
or clicking its submit button), as a request you see in the request panel like any other. Brickle
doesn't save form data or passwords anywhere.

Every request a page makes is listed in the **request panel** (F12 or Ctrl+Shift+E, or click the
"N blocked · M requests" button). Each entry shows whether it was sent, blocked by a filter, or
denied by you, plus any tracking parameters removed and any HTTPS upgrade. It also says, in plain
words, what the request was for: which company a known tracker belongs to and what it does, what
the request carried (your cookies, this page's address, ID-like values) or would have, had it not
been blocked, and which filter list blocked it. On sites where you allowed JavaScript, a note at the
top says when the page's scripts read enough details of your browser (screen size, time zone,
processor cores…) to look like fingerprinting; Brickle gives those the same answers in every copy.
That comes from a table built into Brickle; nothing is looked up online, and it only describes what
Brickle can see. Click a row to block
that host, or to unblock it. Your choices are saved as filter rules in
`~/.config/brickle/rules.txt` and always take priority over the filter lists.
`brickle requests URL` prints the same list in the terminal, and `brickle filters update` prints
every request it makes.

*Enforced by:* `tests/privacy.rs`
- `no_network_without_a_request_from_you`: runs Brickle with every proxy variable pointed at a
  trap that records connection attempts, and fails on any.
- `a_mistyped_option_is_refused_not_opened_as_an_address`: a command-line option Brickle doesn't
  know is an error, never a page load or a search.
- `settings_never_come_from_the_folder_brickle_is_started_in`: an empty or relative
  `XDG_CONFIG_HOME` or `XDG_DATA_HOME` means the folder in your home, never the current one.
- `only_net_rs_talks_to_the_network`: fails if any code outside `src/net.rs` opens sockets.
- `blocking_stripping_and_firefox_headers`: checks that blocked and denied requests never reach
  the server.

## 3. No AI

Brickle has no AI features: no assistants, chatbots, summaries, "smart" suggestions,
translation models or AI-based anything. It never sends page content or your activity to an
AI service, and it doesn't ship or download models.

*Enforced by:* `deny.toml` bans known AI/LLM client and inference crates from the dependency
tree. CI runs `cargo deny check` on every push.

## 4. Blend in, don't stand out

Brickle identifies as **vanilla Firefox on Linux**, with the same `User-Agent`, `Accept`,
`Accept-Language` (`en-US,en;q=0.5`), `Accept-Encoding`, `Sec-Fetch-*` and `Priority` headers
Firefox sends, in Firefox's order. A unique name like "Brickle/0.1" would make you trackable on
its own. The version is `FIREFOX_VERSION` in `src/net.rs`, with its release date. Firefox
ships every two weeks and an old version number is rare in the wild, so a Brickle build that's a
few weeks old works out from the date which version is current and presents as that, without
asking anyone. It assumes at most six releases (about three months); past that, in case Mozilla
changed the schedule, it stops guessing and the request panel and command line ask you to update
Brickle.

Limits, honestly:
- Brickle's TLS handshake comes from rustls, not Firefox's NSS, so services doing TLS
  fingerprinting (JA3/JA4) can tell the difference. It can't be made to match: Firefox offers
  cipher suites rustls doesn't implement and extensions rustls has no way to send, and it offers
  HTTP/2, which Brickle doesn't speak. A handshake tweaked to be "closer" would still not be
  Firefox's, and it would be one only Brickle sends, so it would single you out. Brickle keeps
  the stock rustls handshake instead, with one change: it never resumes a TLS session. Every
  connection is a full handshake, because a resumed session hands the server a ticket it issued
  earlier, and a host embedded on many sites (a CDN, an analytics server) could use it to link
  your visits across sites, whatever your cookies. That leaves out the one extension that asks
  for TLS 1.2 tickets; otherwise the handshake is any rustls client's
  (`tls_handshake_is_stock_rustls_without_resumption` in `src/net.rs` checks both). Connections
  aren't reused either, so nothing carries over from one request to the next.
- Brickle sends no `Referer` header at all, which is stricter than Firefox's default.
- JavaScript is off unless you allow a site (rule 9). With it off there is very little else to
  fingerprint. With it on, scripts see Firefox's `navigator` values, a fixed 1920x1080 screen,
  UTC as the time zone, and the window size rounded down to steps of 200x100 px (like Firefox's
  letterboxing). There's no canvas, WebGL, audio or font list to probe.
- Which picture a page's `<picture>` or `srcset` gets requested is chosen for a fixed 1x pixel
  density and that same rounded window size, so the file fetched doesn't reveal your screen's
  pixel ratio or exact window width.
- Fonts are the same for everyone. Brickle draws every page with its own bundled fonts and never
  reads the ones installed on your computer, and it doesn't download web fonts (`@font-face`), so
  neither which fonts you have nor which ones a page fetches can identify you. Pages asking for
  Arial, Times New Roman, Courier New or system fonts get look-alikes with the same letter widths. A determined script can
  still tell Brickle from Firefox, for example by which APIs exist.

**Files you send.** A file field opens your desktop's own file dialog (zenity or kdialog), and
only when you click the field yourself: a page can't open it, and it never lists your folders to
the page. The browser keeps the file you chose; the page and its scripts learn only its name, size
and type, never its contents. When you send the form, the browser puts the file in at that
moment, in the place the page's form left for it, and only a file you chose for that page's field
can go out that way, at most 64 MB in all (a field with `multiple` takes up to 100 files). A
script can put the files you chose into a `FormData` and send it with `fetch` or
`XMLHttpRequest`, as on other browsers: the browser fills them in the same way, and the request
follows the usual rules for scripts (to the page's own site, unless you allowed more). The script
still never reads the contents.

## 5. HTTPS-only

Every `http://` address is upgraded to `https://`. If a site doesn't support HTTPS, Brickle
shows a warning page and loads plain HTTP only if you click "Continue to HTTP site", for that
site, for this session. Pages loaded that way are marked **Not secure**. Secure pages can't
load insecure stylesheets (mixed content). Redirects are re-checked at every hop, so a site
can't redirect you down to HTTP. Local network addresses (`localhost`, `192.168.x.x`, …) are
exempt, as in Firefox.

A certificate that fails verification is not the same as "no HTTPS": it can mean someone is
intercepting the connection. Brickle shows a certificate error page with no way to continue,
and never offers plain HTTP instead.

Certificates are checked for **revocation** with CRLite, as in Firefox: compact filters of every
revoked certificate, downloaded by `brickle filters update` (from the rustls project's
republication of Mozilla's data, each file checked against its published SHA-256). Everyone
downloads the same files and the lookup happens on your computer, so no certificate authority
learns which sites you visit (unlike OCSP). A revoked certificate is refused like any invalid
one, with no way to continue. Every certificate the server sent (or you trust) with the issuer's
name is looked up, so decoys can't hide the real issuer, and a server that sends more than 16 of
them is refused. Without the data, or for certificates newer than it, sites load as before;
`brickle filters status` shows how old it is.

*Enforced by:* `https_only_asks_before_using_plain_http`,
`bad_certificates_are_refused_not_downgraded` and
`missing_root_certificates_are_explained_not_downgraded` in `tests/privacy.rs`.

## 6. Content blocking

Brickle has a built-in blocker that reads the same lists as uBlock Origin: EasyList,
EasyPrivacy, and uBlock's filters, Privacy and Unbreak lists. Blocked requests are never sent.
Element-hiding rules hide ads and trackers on the page, and pages can't override them. A page
that is itself on a list shows a warning first, with an option to visit it anyway.

Lists are **not** bundled and are never updated automatically, because an automatic update
would be a request you didn't ask for. Run `brickle filters update` to download or refresh them.
It tries the official sources first, then uBlock Origin's GitHub mirror, and prints each request.
`brickle filters status` shows what's installed.

## 7. Tracking parameters are stripped

Before any request, Brickle removes known tracking parameters (`utm_*`, `fbclid`, `gclid`,
`msclkid`, `mc_eid`, `igshid`, `_hsenc`, … see `src/urlclean.rs`), plus any `$removeparam`
rules from the filter lists. The request panel shows what was removed. Credentials embedded in
a link (`https://user:pass@host/`) are removed too, and never sent.

## 8. Cookies

- **Session-only by default.** Cookies live in memory and are deleted when Brickle closes.
- **Keep list.** Sites you choose (the "Keep after closing" button in the request panel, or
  `brickle cookies keep SITE`) keep their cookies across restarts, so you stay logged in.
  The list is `~/.config/brickle/keep-cookies.txt`; their cookies are saved, readable only by
  you, in `~/.local/share/brickle/cookies.txt`.
- **No third-party cookies, ever.** A request carries cookies only when it goes to the same site
  as the page you're on, and only that site can set them. Cookies are also partitioned by the
  site you're visiting, as with Firefox's Total Cookie Protection.
- **No bounce tracking.** Cookies set while a link redirects you through another site on the way
  to the real page are dropped.
- **Safer defaults.** A cookie without `SameSite` is treated as `Lax`. `Lax` cookies go along
  when you follow a link to their site from another one, but not with a form another site
  POSTs there, so a hostile page can't submit forms on your behalf with your login; `Secure` cookies only go
  over HTTPS (plain HTTP to your own computer, `localhost`, is the one exception; other
  local-network devices don't count); a plain-HTTP response can't overwrite, shadow or delete a
  `Secure` cookie; lifetimes are capped at 400 days; cookies for a whole public suffix (like
  `.co.uk` or `.github.io`) are refused.
- **Visible.** The request panel shows the cookies each request sent, set and was refused, and a
  "Forget" button deletes a site's cookies.
- **Out of the renderer's reach.** Only the browser process holds cookies; sandboxed page
  renderers never see them.

Brickle stores no other site data: no local storage, no cache.

*Enforced by:* `cookies_first_party_only_and_session_only` in `tests/privacy.rs`, and the tests
in `src/cookies.rs`.

## 9. JavaScript: off unless you allow an origin

- **Off by default.** Pages' scripts aren't downloaded or run. `<noscript>` content is shown
  instead.
- **Temporary by default, limited to an origin.** The JavaScript button allows or blocks
  the exact scheme, host and port for this session. A separate **Save** button persists a
  grant, visibly labeled **Saved**. `brickle js allow URL` also saves that origin;
  `brickle js block URL` revokes it. The saved list is `~/.config/brickle/js-sites.txt`.
  A bare hostname means its HTTPS origin. Old hostname-only entries are narrowed to
  that HTTPS origin; HTTP and subdomain grants may need to be allowed again. Session
  denials override saved grants without deleting them. `--js` allows all origins for
  one run, with explicit session denials still respected.
- **Scripts' requests go through the browser.** `fetch` and `XMLHttpRequest` work, but the
  browser makes every request, with the same checks as for anything else: they're listed in the
  request panel (as "xhr"), and your rules, the blocker (including `$xmlhttprequest` rules),
  HTTPS-only and the local-network block all apply. Scripts can't set headers that are the
  browser's business (cookies, origin, referrer, user agent and the like).
- **Scripts only talk to their own site.** A script's `fetch`/`XMLHttpRequest` to another site
  (another registrable domain: `api.example.com` is the same site as `www.example.com`) isn't
  sent. Neither is an image, stylesheet or script a script puts on the page from another site,
  so a script can't smuggle what it learned out in an image address. Files written in the page
  as the server sent it load as usual. JavaScript modules follow the same line: files a module
  imports with an `import` written at its top load like the page's own scripts (they're fixed in
  the files before anything runs), while `import()` calls, which running code can point anywhere,
  count as a script's requests and stay on the page's site unless you allowed more. Modules are
  also fetched as other browsers fetch them, under CORS: a module from another origin goes
  without your cookies for it, and is only used if that origin says it may be shared with the
  page; and a module file is only run if the server says it's JavaScript. These show in the request panel as "BLOCKED (script
  sending to another site)"; clicking one adds an allow rule for just that site and kind of
  request (`@@||api.other.example^$xhr,domain=example.com`), which also overrides the filter
  lists for it. A request that's redirected is checked again at every hop before anything is sent
  there, so an allowed address can't bounce it on to one you didn't allow. What a script sends to
  its own site can't be stopped: the site could pass it on from its servers anyway. The renderer tells the browser which files a script added; a
  renderer taken over by an exploit could lie about that, though the sandbox still holds.
- **Other sites' data stays theirs (CORS).** Where you allowed a script to reach another site, it
  only sees the answer if that site allows it (`Access-Control-Allow-Origin`). Otherwise the
  response is withheld and the panel says so. A request that isn't "simple" (another method,
  or headers of its own) is sent only after a CORS preflight: an `OPTIONS` request without
  cookies, through the same checks, asking whether the server takes it. Yes answers are
  remembered for the session, for as long as the server says (at most two hours). Redirects get
  the same treatment at each hop: a cross-origin redirect must allow the page before it's
  followed, a non-simple request gets a preflight for each new origin, a script's
  `Authorization` header never follows it to another origin, and `fetch`'s `mode`
  (`same-origin`, `no-cors`) and `redirect` (`error`, `manual`) are enforced by the browser.
- **The site's own Content Security Policy holds.** A page's `Content-Security-Policy` (header or
  `<meta>`) decides which of its scripts run (nonces, hashes, hosts, `'strict-dynamic'`, inline
  scripts and handlers only with `'unsafe-inline'`, `eval` only with `'unsafe-eval'`) and where
  scripts may send requests (`connect-src`), at every redirect hop too, so a script injected into
  a site you allowed is held to what the site's authors allowed. Its `form-action` decides where
  its forms may send what you type, with or without scripts, checked by the browser at every
  redirect, and `base-uri` where a `<base href>` may point. Brickle never sends CSP violation
  reports: that would be a request you didn't ask for.
- **Scripts are what the site said they are.** A script whose `integrity` hash doesn't match
  isn't run, and a file served as another type with `X-Content-Type-Options: nosniff` (or as an
  image, audio, video or CSV, nosniff or not) never runs as a script.
- **No beacons.** `navigator.sendBeacon` sends nothing, and an image a script makes but doesn't
  put on the page (`new Image().src = ...`, the usual tracking pixel) loads nothing. Images a
  script adds to the page from its own site load like any other image (rule 10).
- **Cookies for scripts** follow the cookie rules (rule 8): no third-party cookies, ever.
  `document.cookie` shows only the page's own non-HttpOnly cookies; scripts can't see, create or
  replace HttpOnly ones (those are how sites keep you logged in). `localStorage` and
  `sessionStorage` only last as long as the page.
- **Navigation from scripts** (`location.href = ...`) goes through the same checks as a link,
  only to web addresses, and a page that keeps redirecting itself is stopped.
- **Sandboxed, interpreted, bounded.** Scripts run in the sandboxed renderer, in Boa, a
  JavaScript interpreter written in Rust with no JIT. Loops and recursion are capped. If scripts
  hang or crash, the page is shown without them after at most 15 seconds.

*Enforced by:* `javascript_is_off_by_default_and_its_requests_follow_the_rules`,
`script_requests_are_checked_at_every_redirect`, `the_servers_content_security_policy_is_enforced`
and `forms_submit_through_the_browser` in `tests/privacy.rs`, and the tests in `src/js.rs`,
`src/csp.rs`, `src/page.rs` and `src/cookies.rs`.

## 10. Images

Images on a page (`<img>`, and CSS `background-image`s) are requests like any other: listed in the request panel (as "img"),
with your rules, the blocker (including `$image` rules, which most tracking pixels match),
tracking-parameter stripping, HTTPS-only, the local-network block and the cookie rules (no
third-party cookies) applied to each. Brickle sends Firefox's headers for images. Each image is
fetched once per page, and a page gets at most 300 images and 64 MB of them.

PNG, JPEG, GIF, WebP and SVG are shown (animated GIFs play; WebPs show only their first frame). An SVG is drawn
as a plain picture in the sandboxed renderer: its shapes, gradients, clipping, filters and text.
Text uses Brickle's own bundled fonts, chosen as for web pages (Arial is Liberation Sans), never
the ones on your computer. Its scripts and links are ignored, and it can't load anything, so
images, fonts or files it points to are never fetched or read. `data:` images are decoded without any request.

`<img loading=lazy>` is fetched only when you scroll within 1250 px of it, and only on pages
whose scripts you allowed. Without scripts every image loads with the page, as the HTML
standard asks: otherwise the order of image requests would tell the site how far you scrolled,
which it couldn't learn any other way.

*Enforced by:* `images_follow_the_rules` in `tests/privacy.rs`,
`lazy_images_wait_until_you_scroll_near` in `src/page.rs`, and the tests in
`src/network.rs` and `src/filter.rs`.

## 11. The clipboard is yours

Brickle reads the clipboard only when you press `Ctrl+V` or `Shift+Insert`, and only to type what's
on it into the address bar or the form field you're in, as if you'd typed it yourself. It writes
the clipboard only when you press `Ctrl+C` or `Ctrl+X` (to copy the address, your selection, or
what you selected in a form field). Only the browser process can reach the clipboard; sandboxed
pages can't, and scripts have no clipboard API (`navigator.clipboard` is missing and
`document.execCommand` does nothing). Text from a form field comes from the page's renderer, so
the browser takes it only in answer to `Ctrl+C` or `Ctrl+X`, at most 1 MiB, and never from a
password field.

What you copy from a page is what you saw. Text a page hides from you isn't selectable: text
that's transparent or the colour of what's behind it, smaller than 4px, pushed off the page, clipped
away by an `overflow` box, or covered by something opaque painted over it. Copied text also loses
invisible characters that change what it means or how it shows: control characters, direction
overrides, zero-width spaces, soft hyphens and Unicode tag characters. So a command you copy
can't carry a hidden `; curl … | sh`. The same characters are taken out of text copied from a form
field.

*Enforced by:* `hidden_text_is_not_copied` and `select_drop_down_and_field_keys` in `src/page.rs`,
`invisible_characters_are_not_copied` and `field_text_is_cleaned_too` in `src/select.rs`, and
`renderers_reach_the_clipboard_only_when_asked` in `src/tab.rs`.

## What Brickle does store

- `~/.config/brickle/rules.txt`: the block and allow rules you make in the request panel.
- `~/.local/share/brickle/filters/`: downloaded filter lists.
- `~/.config/brickle/js-sites.txt`: the exact origins where you saved JavaScript permission.
- `~/.config/brickle/keep-cookies.txt` and `~/.local/share/brickle/cookies.txt`: the sites whose
  cookies you keep, and those cookies.
- `~/.config/brickle/text-size`, `interface-size` and `interface-theme`: your text and interface
  sizes and whether the interface is light or dark, the same for every site; `panel-width` and
  `bookmarks-toolbar`, the request panel's width and whether the bookmarks toolbar shows.
- `~/.local/share/brickle/bookmarks.txt`: your bookmarks (address and title, one per line). Nothing
  is ever fetched for them: no icons, no previews.

There is no history file. Back/forward history, and the closed tabs `Ctrl+Shift+T` can reopen,
exist only in memory while the window is open.

## Local security status

`brickle security status` reads local build identity, the embedded dependency-lock hash,
filter-file ages, CRLite availability/age, and saved JavaScript/cookie exceptions. It does
not contact an update service or advisory database. Browser build age and dependency-lock
identity do not establish that software is current or free of vulnerabilities. Missing,
future-dated or mismatched audit metadata is reported as unknown. The request panel shows
a startup snapshot; rerun the command or restart after manually updating security data.
Only `brickle filters update` downloads the lists and CRLite data, at your request.
