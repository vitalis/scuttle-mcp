<img src="docs/assets/banner.svg" width="100%" alt="Scuttle, in neon letters beside a glowing neon crab in a terminal window">

## scuttle-mcp

[![License: MIT or Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-b7410e?labelColor=2b2b2b)](#license)
[![Rust 1.100 or newer](https://img.shields.io/badge/rust-1.100%2B-b7410e?labelColor=2b2b2b)](Cargo.toml)
[![Platform: macOS on Apple silicon](https://img.shields.io/badge/platform-macOS%20arm64-b7410e?labelColor=2b2b2b)](#quickstart)

**The web, one scuttle away.** A Rust MCP server that lets your AI agent read web pages, PDFs and images, with optional search.

[Quickstart](#quickstart) · [Tools](#tools) · [Security](#security) · [Verifying downloads](#verifying-downloads) · [Docs](#documentation)

### Quickstart

For macOS on Apple silicon.

1. Install the server into `~/.local/bin`:

   ```sh
   curl --proto '=https' --tlsv1.2 -fsSL https://github.com/vitalis/scuttle-mcp/releases/download/v0.3.0/scuttle-mcp-installer.sh | sh
   ```

   Or download, verify, then run (with the [GitHub CLI](https://cli.github.com)):

   ```sh
   curl --proto '=https' --tlsv1.2 -fsSL -o scuttle-mcp-installer.sh https://github.com/vitalis/scuttle-mcp/releases/download/v0.3.0/scuttle-mcp-installer.sh &&
   gh release verify-asset v0.3.0 scuttle-mcp-installer.sh -R vitalis/scuttle-mcp &&
   sh scuttle-mcp-installer.sh
   ```

2. Add it to your MCP client. For Claude Code:

   ```sh
   claude mcp add --scope user scuttle -- "$HOME/.local/bin/scuttle-mcp"
   ```

3. Check that it connects:

   ```sh
   claude mcp list
   ```

4. Ask your agent to fetch `https://example.com`.

[Other ways to install](docs/install.md), including building from source · [Verifying downloads](#verifying-downloads)

<details>
<summary>Other MCP clients (untested)</summary>

Only Claude Code was tested. Many clients accept this stdio entry. Replace the path and check your client's docs.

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

</details>

Web pages and PDFs work with no other service. To render JavaScript pages, [set up headless Chromium](docs/configuration.md#headless-chromium).

#### Optional search

`web_search` needs your own SearXNG instance and returns an error until you [set one up](docs/configuration.md#web-search-with-searxng). The setup was tested with Podman on macOS, not Docker.

### Tools

| Tool | What your agent gets |
|---|---|
| `web_fetch` | A web page, text file or PDF as text, long ones a window at a time, or an image. Set `render_js: true` to run a page's JavaScript first |
| `pdf_page` | One PDF page as a PNG, for scans and diagrams |
| `web_search` | Titles, URLs and snippets from your SearXNG |

<details>
<summary>Example calls and results</summary>

**Results are illustrative examples,** with `…` for omitted values.

**web_fetch**

```json
{"name": "web_fetch", "arguments": {"url": "https://example.com"}}
```

The first block describes the text and the second is the text itself:

```json
{
  "content": [
    {"type": "text", "text": "{\"url\":\"https://example.com/\",\"status\":200,\"kind\":\"text\",\"start_index\":0,\"returned_chars\":9873,\"total_chars\":51234,\"next_index\":9873}"},
    {"type": "text", "text": "…"}
  ]
}
```

While `next_index` is not `null`, read on from there. Each call fetches the page again.

```json
{"name": "web_fetch", "arguments": {"url": "https://example.com", "start_index": 9873}}
```

**pdf_page**

```json
{"name": "pdf_page", "arguments": {"url": "https://example.com/paper.pdf", "page": 3}}
```

```json
{
  "content": [
    {"type": "text", "text": "PDF page 3 from https://example.com/paper.pdf"},
    {"type": "image", "data": "…", "mimeType": "image/png"}
  ]
}
```

**web_search**

```json
{"name": "web_search", "arguments": {"query": "rust ownership", "max_results": 3}}
```

```json
[{"title": "…", "url": "https://…", "snippet": "…"}]
```

</details>

[Parameters, output, errors and limits](docs/tools.md)

### Security

**This is not a sandbox.** The protections only reduce risk. Treat everything returned as untrusted. For stronger isolation, run the server where it can't reach anything sensitive and enforce network rules outside it.

Address blocking is always on:

- **Local networks are refused.** This includes loopback, private, link-local and other reserved IPv4 and IPv6 ranges. Your machine's interface addresses, even public ones, and their netmask-defined on-link ranges are blocked too. The one exception is [rendering local pages](docs/security.md#rendering-local-pages), which is off unless you set `SCUTTLE_MCP_LOCAL_RENDER=1`. `SCUTTLE_MCP_BLOCK` adds your own IP addresses and ranges to what is refused for `web_fetch`, `pdf_page` and pages rendered through the browser proxy.
- **Connections are checked.** A hostname is refused if its DNS answer contains any blocked address. For fetching and rendering, checks apply to redirects and to the address actually connected to. If network interfaces can't be listed, the server blocks.
- **Rendering is filtered.** With local rendering on, a render of a localhost URL can load only from `localhost`, `127.0.0.1` and `[::1]`. Other renders can reach only allowed public addresses.
- **Parsing is contained.** HTML and PDFs are processed in child processes with time and memory limits. A crash or exceeded limit returns an error, and the server keeps running.

Key limits:

- **With `SCUTTLE_MCP_LOCAL_RENDER=1`, localhost is reachable.** With `render_js`, your agent (even a prompt-injected one) can read any web service on any localhost port and send it GET requests. Scripts on a rendered local page can also send other requests, such as POSTs, to localhost ports. Leave it unset if that's a problem.
- **Search shares your queries.** Search engines receive your queries and, unless you route SearXNG differently, see your network address. They may block requests, show CAPTCHAs or forbid automated use, so check their rules.
- Chromium has a time limit but **no memory limit**. Finished replies waiting to be sent are not capped either, so a client that reads slowly or not at all can make the server's memory grow.
- **Slow DNS can affect other calls.** Direct fetches have 8 lookup slots that renders can't use. Public renders share another 8, with at most 4 per running render. A render's own slow or unanswered names can also make its other resources fail, because time spent waiting for one of those 4 places counts toward the 10-second lookup limit. IP addresses in public renders need no slot. A lookup the system resolver hasn't answered keeps its slot, so slow names left by earlier renders can make later renders' lookups fail for a while, and slow names in fetched URLs can do the same to later fetches.
- **Address blocking, including your block list, does not cover your SearXNG endpoint.** Search follows up to 5 redirects that keep the endpoint's scheme, host and port, and refuses a redirect that changes them.
- Ranges known only from routing tables, such as VPN routes, are not blocked unless you list them in `SCUTTLE_MCP_BLOCK`. Your router's public address may be reachable unless listed.
- Browser tests don't prove there are no ways around the proxy or no DNS leaks. In particular, they don't capture DNS packets.
- Direct requests ignore system proxy settings, so fetching fails on networks that require a proxy.
- There has been no human security audit. AI agent reviews were run during development, including one on 2026-11-29 that read the server code as it then stood without running it. Features added since, including the new renderer in 0.3.0, came after that review, and none since has covered the whole server.

[All protections and known gaps](docs/security.md)

### Verifying downloads

The installer has the version and the SHA-256 of each archive written into it. It downloads over HTTPS only, installs nothing if a check fails, and a partly downloaded copy of it runs nothing. It never uses `sudo` or edits shell profiles.

**It cannot vouch for itself.** The one-line command checks nothing about the installer before running it. The installer and its hashes also come from the same release, so whoever can publish a release controls both. To check a file against something outside it, verify it before you run it.

From strongest to weakest, with the file you downloaded, here the installer:

1. **Provenance:** the file was built by this repository's release workflow at that tag.

   ```sh
   gh attestation verify scuttle-mcp-installer.sh --repo vitalis/scuttle-mcp --signer-workflow vitalis/scuttle-mcp/.github/workflows/release.yml --source-ref refs/tags/v0.3.0 --deny-self-hosted-runners
   ```

2. **Release integrity:** the release is immutable and the file matches it.

   ```sh
   gh release verify v0.3.0 -R vitalis/scuttle-mcp
   gh release verify-asset v0.3.0 scuttle-mcp-installer.sh -R vitalis/scuttle-mcp
   ```

3. **Checksum only:** this catches corruption, not tampering. [How to check an archive](docs/install.md#checksum-only).

Provenance shows where a file came from, not that the code is safe. [More on verification](docs/install.md#verifying-downloads)

### Documentation

[Installing](docs/install.md) · [Configuration](docs/configuration.md) · [Tools](docs/tools.md) · [Security](docs/security.md) · [Troubleshooting](docs/troubleshooting.md)

MCP Registry name: mcp-name: io.github.vitalis/scuttle-mcp

<details>
<summary>Development and source layout</summary>

With [mise](https://mise.jdx.dev), `mise.toml` provides the tool versions and tasks:

```sh
mise install       # the tools listed in mise.toml
mise run setup     # headless Chromium
mise run check     # lint, dependency and test checks; `mise tasks` lists all tasks
mise run test:release-tooling   # release scripts and installer
prek install       # Git hooks: lint on commit, tests on push
```

The mise tasks and CI run tests with [cargo-nextest](https://nexte.st). Without mise:

```sh
cargo test
cargo test -- --ignored   # tests that need headless Chromium
```

The tests start local servers and use `/bin/sh`, `curl`, `ps`, `kill` and `perl`. Local pages cannot be fetched directly, so tests that need to do so call the tools in-process with a test-only name for a local server. To run the real-server tests against a release build, add `--release`.

| File | Contents |
|---|---|
| `src/main.rs` | Tools, URL checks, fetching, search |
| `src/config.rs` | Settings read from the environment at startup |
| `src/network.rs` | Which addresses may be reached |
| `src/proxy.rs` | Filtering proxy for browser rendering, built on `hyper` |
| `src/worker.rs` | Child processes, their limits, and the browser supervisor |
| `src/sweep.rs` | Browser run folders and removal of leftovers |
| `src/cdp.rs` | Drives a render over the DevTools pipe |
| `src/html.rs` | HTML to text, with link footnotes |
| `src/window.rs` | The part of a long text that one call returns |

</details>

### License

Licensed under either the [MIT license](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE), at your option.
