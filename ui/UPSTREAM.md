# The vendored UI, and what came with it

`ui/` is the `app-ui` directory of **scanservjs 3.3.0** (Vue 3 + Vuetify, built with Vite),
kept here so the scan page is ours to change and so removing scanservjs from the box does not
take the frontend with it.

## Where it came from

| | |
|---|---|
| Upstream | `github.com/sbs20/scanservjs`, tag `v3.3.0`, commit `1fe80e0` |
| Taken as | `https://api.github.com/repos/sbs20/scanservjs/tarball/v3.3.0` |
| Tarball | 973,480 B, `sha256 eb46e298fedf675f0a414b5fbd1d2ced883fe9fe6474cac62c56fbe1518acff1` |
| What was copied | `app-ui/` only — 58 files, 457,884 B, without `node_modules` or `dist` |
| License | **GPL-2.0-only**, `ui/LICENSE`, `sha256 db296f2f7f35bca3a174efb0eb392b3b17bd94b341851429a3dff411b1c2fc73` — the same bytes as upstream's |

The fetch needs `api.github.com`, which this Windows box cannot reach (github.com:443 times
out, `raw.githubusercontent.com` fails at connect) but the server can. So: `ssh` + `curl` to
`/tmp`, `scp` down, unpack. `jsDelivr` (`cdn.jsdelivr.net/gh/sbs20/scanservjs@v3.3.0/…`)
serves the same files one at a time from here and is the fallback; it is slow enough to hang
on a request, which is why it is not the first choice.

## What came with it, and what that means for the build

`ui/` is GPL-2.0-only and the rest of this repository is MIT, so these files stay a separate
work that the daemon reads off a disk rather than bytes of ours:

- `ui/dist` is **built and installed as files on disk** and served over HTTP. It is never
  `include_str!`/`include_bytes!` into `airsand`.
- Nothing in `crates/` may `use` or link anything from `ui/`.
- `ui/` keeps its own `LICENSE`, and its files stay GPL-2.0. Editing them is fine;
  re-licensing them is not.

The arrangement is also what the build wants: with the front end on disk, the cross build stays
one `cargo` command and no node step ever runs on the armv7 box. See `ROADMAP.md` for the
endpoints the page expects.

`ui/preview/default.jpg` (265,317 B, `sha256 108351818aeed390f1797c23cc2ed06f7796f89b7d3b4115e2c60591cdfc8950`)
came the same way — it is the picture scanservjs shows in the crop box before anything has been
previewed, taken from `/var/lib/scanservjs/preview/default.jpg` on the box. It is installed into
the spool's `preview/` directory and served as-is by `GET /api/v1/preview`; it is not encoded by
this daemon and not linked into it.

## Build

`./scripts/ui.sh` on this machine — the box is armv7 with 931 MB and has no business running
`vite`. First verified run: `npm ci` 234 packages in 34 s, `vite build` 1.42 s, and the four
outputs were **byte-identical** to the `scanservjs_3.3.0-1` package installed on the box:

```
88f4a345e30feeb666d85807ef5c8fb5a5e75dd86ee1896dc1e0acf45004f4bb  index.html
540527eb47c73e67e97ebef75724cba7f181105cfb62a67abebdcb6e1eed70f6  assets/favicon-C1GGhMT2.ico
adebf739194c36815320a987238d6b536ff5949b281f318aec025834460299b1  assets/index-CYvHSrdl.css
2d3a2c622a3e95aa6bbfabc21de9cd18045f18235af2184b3fcb5582e0afd460  assets/index-WW9n6Drd.js
```

That is the point of vendoring rather than copying the installed bundle: the build is
reproducible, so anything in it can be changed.

## What we have changed

**2026-12-27 — the name, and only the name.** The page is **AirScand**, with scanservjs credited:

| File | Change |
|---|---|
| `src/locales/*.json` | `global.application-name` → `AirScand` in all 20 that carry it. The `about.main` prose is untouched, so it still describes scanservjs and still says so |
| `index.html` | `<title>` and the noscript sentence |
| `src/classes/manifest-builder.js` | PWA `name` / `short_name` |
| `src/components/About.vue` | the heading is plain text now, and below it: `Powered by scanservjs` linking to `https://sbs20.github.io/scanservjs/`. `© 2016 - … Sam Strachan` stays |
| `package.json`, `package-lock.json` | `name`: `scanservjs-ui` → `airscand-ui` |

Nothing else: no component logic, no API call, no style. The build above therefore no longer
matches upstream byte for byte — `assets/index-DOyoM6hz.js` (806,785 B,
`f90710ff38518b05eb459cce9fb7539ad1bea3066ff685ad0af7617bda124641`) and `index.html` (686 B,
`35dcfbe667b83c0434b7b448f8bb0fc0e78df4b007c41a0366c8d91fe3477128`) moved, and
`assets/index-CYvHSrdl.css` and `assets/favicon-C1GGhMT2.ico` did not. The unchanged CSS and icon
are the evidence that the diff is branding and nothing else.

**2026-12-27 (#77) — 取消 says so.** The first change to component logic, and one API call:

| File | Change |
|---|---|
| `src/components/BatchDialog.vue` | the cancel button is `@click.prevent="cancel"` instead of `show = false`; `cancel()` mirrors `finish()` — close, then call `onCancel` if the caller gave one. `data()` and `open()` carry the new callback |
| `src/components/Scan.vue` | the dialog's `options` gain `onCancel`, and a `stopBatch()` method posts `api/v1/scan` with `batch: "cancel"` on a *clone* of the request, resets `request.index = 1`, then re-reads the preview |

Upstream's cancel closes the dialog and tells the server nothing, which is sound where it runs: its
`data/temp` is wiped by the next `firstPass`. This daemon keeps a run's pages in a `.batch-…` directory
under the spool that only the batch's own owner deletes, so a dialog that leaves without saying so left the
pages behind — the report was 「扫批后，直接取消，就会出现 .batch-… 的目录，一直清不掉了」. The clone matters:
`request.batch` is the mode the person chose, and overwriting it with `"cancel"` would make the next press
a second cancel rather than a new run. Built bundle: `assets/index-BMCuHHmk.js`.

