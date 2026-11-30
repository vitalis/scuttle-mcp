# Troubleshooting

## The server does not connect

- Running the server by hand just waits for input. That is normal: stdout carries only protocol messages.
- Use the absolute path to the executable. If you build from source, rebuild with `cargo build --release --locked` after changes.
- An invalid `SCUTTLE_MCP_SEARCH_URL`, `SCUTTLE_MCP_LOCAL_RENDER` or `SCUTTLE_MCP_BLOCK` stops the server at startup. The reason is printed to stderr.
- Run `claude mcp list` to see Claude Code's connection status.

## "Blocked a local, private or block-listed address"

Local, private and block-listed targets are blocked, including hostnames that resolve to them. `SCUTTLE_MCP_BLOCK` also overrides local rendering. To render your own development server, set `SCUTTLE_MCP_LOCAL_RENDER=1` and use a `localhost`, `127.0.0.1` or `[::1]` URL with `render_js: true`.

There is no setting for direct local fetches or for other private-network addresses.

If a public site is blocked, check what its name resolves to and compare it with `SCUTTLE_MCP_BLOCK`. A VPN, corporate DNS, ad blocker or NAT64 network can return private or reserved addresses.

With `render_js`, this is an error when the requested page, or one it navigates to, is refused. Refused subresources only raise `blocked_requests`.

## A rendered page is marked unsettled or did not stay still

A limit ended the render before the page settled, for example because it kept reloading, navigating or opening dialogs, or because its scripts kept the browser too busy to answer. With `settled: false`, the copy may be incomplete or out of date. If no copy could be had, the call fails. Try without `render_js`.

## A heavy page renders incompletely or fails with too many requests

Each render may make at most 1,000 requests and tunnels, and later ones are refused. A heavy page, such as an unbundled development server that loads each module separately, can reach this. Scripts or other files then fail to load, so content can be missing even if the call succeeds; refused requests count in `blocked_requests`. If a navigation is refused this way, the call fails with `The page made too many requests to render`. Render a bundled or production build instead, if you can.

## Fetching fails behind a proxy

Direct requests ignore proxy settings. See [network side effects](security.md#network-side-effects).

## A rendered local app is missing content

A local render cannot load anything from public hosts, such as CDN scripts or fonts. Serve those files locally.

## "No headless browser found"

Install the Playwright headless shell or set `SCUTTLE_MCP_BROWSER`. See [Chromium setup](configuration.md#headless-chromium).

## Rendering fails on Ubuntu 23.10 or later

Ubuntu 23.10 and later use AppArmor to restrict unprivileged user namespaces, which Chromium's sandbox needs. Chromium documents that this affects developer builds and builds downloaded from the internet, so it can stop headless Chromium from running. Follow [Chromium's guidance](https://chromium.googlesource.com/chromium/src/+/main/docs/security/apparmor-userns-restrictions.md). An AppArmor profile for your browser's executable is narrower than turning the restriction off for the whole system. Check that the profile's path matches your executable, such as `chrome-headless-shell`. Don't turn off Chromium's sandbox: this server renders untrusted pages.

## "Could not reach the search service"

- Check that SearXNG is running: `podman ps`.
- Check that `SCUTTLE_MCP_SEARCH_URL` matches its address and port. The default is `http://127.0.0.1:18888/search`.

## "Search service returned HTTP 403"

JSON output is probably not enabled. Add `json` under `search.formats` as in the [setup](configuration.md#web-search-with-searxng), then run `podman restart searxng`.

## Search returns an empty list

Open the JSON endpoint with `curl` and look at `unresponsive_engines`. CAPTCHAs and rate limits come from the search engines. This project does not try to get around them.

## Podman: "potentially insufficient UIDs or GIDs"

On the tested Mac, the Podman virtual machine had empty `/etc/subuid` and `/etc/subgid` files. Check with:

```sh
podman machine ssh -- 'cat /etc/subuid /etc/subgid'
```

If both are empty, this fixed it for the default `core` user:

```sh
podman machine ssh -- 'sudo usermod --add-subuids 100000-165535 --add-subgids 100000-165535 core'
podman machine ssh -- 'podman system migrate'
```

**`podman system migrate` stops your rootless containers.** It may also affect files that existing containers use, so back up their data first. If your files already list ranges, do not run the first command; consult Podman's documentation.

## "HTML page needs too much memory" or "took too long"

The page exceeds the [conversion limits](tools.md#limits). These limits are fixed in the code.
