# Configuration

`scuttle-mcp --version` (or `-v`) prints the version and exits without starting the server.

## Environment variables

| Variable | Default | Effect |
|---|---|---|
| `SCUTTLE_MCP_LOCAL_RENDER` | unset | `1` lets `render_js` read pages on this machine (`localhost`, `127.0.0.1`, `[::1]`, any port). Any other value, including empty, stops the server at startup. See [Security](security.md#rendering-local-pages). |
| `SCUTTLE_MCP_SEARCH_URL` | `http://127.0.0.1:18888/search` | SearXNG JSON search endpoint. It may be local. A value that is invalid or not Unicode stops the server at startup. |
| `SCUTTLE_MCP_BLOCK` | unset | Comma-separated IP addresses and CIDR ranges to refuse, such as `203.0.114.7,2606:4700::/32`. Spaces around items are ignored; unset or empty means none. An invalid item (including an empty one, host bits set or a zone ID) or a value that is not Unicode stops the server at startup. The SearXNG endpoint is exempt. See [Security](security.md#block-list). |
| `SCUTTLE_MCP_BROWSER` | found automatically | Path of a Chromium-compatible executable for `render_js`. If set, no other browser is tried; a value that is not valid Unicode makes the render fail. |

Set variables in your MCP client's server configuration. The server reads them at startup, except `SCUTTLE_MCP_BROWSER`, which it reads for each render.

Web search connects to `SCUTTLE_MCP_SEARCH_URL` directly. It ignores `HTTP_PROXY`, `ALL_PROXY` and system proxy settings, so a SearXNG instance reachable only through such a proxy will not work.

## MCP clients

### Claude Code

After [installing](install.md) with the installer:

```sh
claude mcp add --scope user scuttle -- "$HOME/.local/bin/scuttle-mcp"
```

To set a variable, put `-e` after the server name:

```sh
claude mcp add --scope user scuttle -e SCUTTLE_MCP_SEARCH_URL=http://127.0.0.1:18888/search -- "$HOME/.local/bin/scuttle-mcp"
```

Use one of these commands, not both. To change an existing entry, run `claude mcp remove scuttle` first. For a source build or another install directory, use that executable's absolute path.

### Other clients

Many clients accept a JSON entry like this one. Replace the path. Only Claude Code was tested; check your client's documentation.

```json
{
  "mcpServers": {
    "scuttle": {
      "command": "/Users/you/.local/bin/scuttle-mcp",
      "args": [],
      "env": {}
    }
  }
}
```

## Headless Chromium

Needed only for `web_fetch` with `render_js: true`.

The server looks in this order:

1. `SCUTTLE_MCP_BROWSER`.
2. Playwright's cached headless shell, under `~/Library/Caches/ms-playwright` or `~/.cache/ms-playwright`.
3. `chromium`, `chromium-browser` or `google-chrome` on `PATH`.

If you have Node.js, Playwright can install the headless shell:

```sh
npx playwright install chromium-headless-shell
```

The macOS Google Chrome application is not found automatically. Testing used Playwright's headless shell; full Chrome and other Chromium builds are untested.

Each render uses a new temporary profile, so it has none of your cookies or sign-ins. A later server start with the same temporary directory tries to remove folders left behind by a crash, if they are yours, still private, have their lock file and nothing holds the lock. Nothing is removed unless the temporary directory itself belongs to you or root and is either not writable by others or has the sticky bit. Old-style `.tmp*` profiles and unfinished `scuttle-new-*` folders are not removed, nor are leftovers from a crash during removal.

## Web search with SearXNG

`web_search` is optional. It sends your query to a [SearXNG](https://github.com/searxng/searxng) instance, which passes it to third-party search engines. Read [the search risks](security.md#web-search) first.

These steps were tested with Podman on macOS. The Docker equivalents (replace `podman` with `docker`) were **not tested**.

1. Create a settings file that enables JSON output. Keep the directory under your home folder: on macOS, the Podman virtual machine could not see `/tmp`.

   ```sh
   mkdir -p "$HOME/.config/scuttle-mcp-searxng"
   cat > "$HOME/.config/scuttle-mcp-searxng/settings.yml" <<EOF
   use_default_settings: true
   server:
     secret_key: "$(openssl rand -hex 32)"
     limiter: false
   search:
     formats:
       - html
       - json
   EOF
   ```

   This overwrites an existing `settings.yml` in that directory. `limiter: false` suits an instance that only your machine can reach. Keep the port bound to `127.0.0.1`.

2. Start SearXNG:

   ```sh
   podman run -d --name searxng -p 127.0.0.1:18888:8080 \
     -v "$HOME/.config/scuttle-mcp-searxng:/etc/searxng" \
     docker.io/searxng/searxng:2026.11.26-b5605b8f2
   ```

3. After a few seconds, check the JSON endpoint. It should print a result count above zero:

   ```sh
   curl -s 'http://127.0.0.1:18888/search?q=test&format=json' |
     python3 -c 'import json,sys; print(len(json.load(sys.stdin)["results"]))'
   ```

The container has no restart policy. After a reboot, run `podman start searxng` (on macOS, start the Podman machine first).

### About this image

The tag is pinned because SearXNG's Brave web engine returned unusable `/go/v1/` links in an older image ([upstream issue](https://github.com/searxng/searxng/issues/6967)). This image disables that engine by default. The server also drops these links.

In testing on 2026-11-28, all results came from one engine (Google CSE) while DuckDuckGo showed a CAPTCHA. If that engine stops answering, searches may return nothing. This can differ on your network. The Wikipedia engine did not load because it requires `SEARXNG_CONTACT_URL`; see SearXNG's documentation if you want it.
