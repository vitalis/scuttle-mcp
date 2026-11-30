# Security

An agent using this server chooses which URLs to fetch, and the pages it reads can contain instructions meant to steer it. Treat all returned content as untrusted. These protections reduce risk; they are not a sandbox. For stronger isolation, run the server where it cannot reach anything sensitive and enforce network rules outside it.

## Local and private addresses

`web_fetch` and `pdf_page` always refuse:

- loopback, private, link-local, carrier-grade NAT, multicast, documentation and other reserved ranges, for IPv4 and IPv6;
- every address on this machine's network interfaces, including public ones;
- other addresses in the same on-link range as an interface, as given by its netmask;
- hostnames whose DNS answer contains **any** such address.

The checks apply to the address actually connected to, so a DNS change between check and connection does not get around them. Redirects are checked too. If the server cannot list network interfaces, it blocks.

### Block list

`SCUTTLE_MCP_BLOCK` lists further addresses to refuse: in URLs, in direct redirects, in DNS answers (one listed record refuses the whole name) and in requests through the browser proxy. The list adds no outside lookups.

- A listed IPv4 address is also refused in its IPv4-mapped form and under the NAT64 prefix `64:ff9b::/96`; other NAT64 prefixes can still carry it.
- IPv6 entries do not cover plain IPv4 addresses, except IPv4-mapped entries of `/96` or longer, which are read as IPv4.
- The list overrides local rendering. If it covers `127.0.0.1` or `::1`, URLs for that address are refused, and so is `localhost` if either is listed.
- It applies to browser traffic only as far as Chromium uses the proxy.

Your public address can change, so update the list when it does. Consider listing it if your router loops it back to itself or to services that trust your device's sign-in, and list known company VPN ranges.

### Rendering local pages

Local rendering is off by default. With `SCUTTLE_MCP_LOCAL_RENDER=1`, you can render `http` or `https` URLs for `localhost`, `127.0.0.1` or `[::1]` with `render_js: true`. Other spellings that normalize to these, such as `127.1`, count too; other names for this machine, such as `app.localhost`, get no local access. This is meant for your own development servers. Direct fetches and `pdf_page` stay blocked, and other private-network addresses cannot be allowed.

**While it is on, an agent can read any web service on any localhost port, and send it requests.** Besides GET requests, scripts on a rendered local page can send others, such as POSTs, and open WebSockets to other localhost ports. A prompt-injected agent can do the same. Do not use this server on a machine where that is a problem.

A local render can load only from those three hosts. A render of any other URL can reach only allowed public addresses. Tests with real Chromium and a simulated public network checked this in both directions for a page redirect, an image, a frame and a WebSocket. See [Browser traffic](#browser-traffic) for what was checked about DNS.

### Browser traffic

Chromium's traffic goes through a filtering proxy inside the server. QUIC is disabled, WebRTC is restricted from sending UDP outside the proxy, and a resolver rule is meant to make the browser's own host lookups fail. The rule is needed because, behind the proxy, WebRTC still looked up hostnames that a page supplied. With a real headless shell on macOS, test pages under public access reached no listener on `127.0.0.1`, `::1` or the machine's IPv4 interface address through fetch, image, iframe, WebSocket, TURN or ICE over TCP, WebRTC UDP or WebTransport. A local page reached only loopback, over TCP. A test checks that the rule makes WebRTC's lookups of `localhost` fail for UDP and TCP candidates, STUN, and TURN over UDP, TCP and TLS (STUN and TURN over UDP with the UDP restriction removed). Another checks, for fetch, image, WebSocket, prefetch, preload, modulepreload and WebTransport requests, that the proxy alone and the resolver rule alone each leave no lookup job in Chromium's network log. That log is not evidence about WebRTC lookups, and it showed nothing for `dns-prefetch`, `preconnect`, speculation rules or an unclicked link, even without protection. IPv6 addresses other than `::1` were not tested. No DNS packets were captured, so this does not prove there are no DNS leaks or other routes.

The proxy has no authentication. It listens on a random loopback port from when a render is prepared until the browser's supervisor process has exited, which can be after a cancelled or failed call has returned; if the supervisor never exits, the proxy stays up. If the server exits or is killed, or the supervisor is killed or crashes, the port can be freed while the browser is still being stopped. A process that has left the browser's process group can also outlive the supervisor. In those cases another program, including another copy of this server, could take the port while a browser process still uses it.

The server drives the browser over a pipe that only its supervisor process holds. No DevTools network port is opened, the browser's sandbox stays on, and the browser cannot write the render's result directly. New windows are blocked. If the proxy refuses a requested or followed document, the call fails. The exceptions are a navigation that is cancelled or replaced by another before it commits, and one that has had no answer when a limit ends the render. The result then comes from another document. Navigations that start after the follow window are not seen: the result is then the earlier page. A host whose DNS answer changes to a blocked address during a render can make that page's own render fail.

### Network side effects

- Direct requests **ignore system proxy settings**, because a proxy would resolve names itself. On a network that requires a proxy, fetching will fail.
- Addresses under the NAT64 prefix `64:ff9b::/96` are judged by the IPv4 address inside them, so public IPv4 sites work and private ones stay blocked. Other NAT64 prefixes are treated as ordinary IPv6 addresses, so a gateway using one could translate them to private IPv4 addresses. Not tested on a NAT64 network.
- The SearXNG endpoint you configure is not subject to blocking, including your block list. Search follows up to 5 redirects only while each keeps the endpoint's scheme, host and port; otherwise the search fails. `localhost` and `127.0.0.1` count as different hosts. Tests covered a change of port, of host between those two names, and from `http` to `https`, including a change of port on a second redirect.

## Hostile content

A `web_fetch` text result has two blocks. The server writes the first, which describes the result. The second is the text converted or extracted from the page or document, with nothing added by the server. The server does not copy a page's text into the first block, and values there are JSON strings, so they cannot pose as other fields. The second block can contain anything, including text that looks like them or like instructions from the server, so take `next_index` and the other fields only from the first. A site still affects some of the first block's values: `url` is the address after redirects, which the site can choose. A rendered page can also choose its path, query and fragment through history changes, within its origin, so treat that text as page content even though it is in the first block. A rendered `url` over 4096 bytes is cut to its origin or scheme. The lengths follow from the page's content. Keeping the blocks apart does not make the text safe, and the client decides how the two are shown to a model. Each call fetches the page again, so a hostile site can return a longer page every time and keep `next_index` from ever becoming `null`. Following it also downloads a long page once for every window, so a caller should stop once it has what it needs.

HTML conversion, PDF text extraction and PDF page rendering run in separate child processes with time and memory limits ([values](tools.md#limits)). A crash or limit there returns an error and the server keeps running. At most two such children, including browser renders, run at once.

Cancelling a request stops its child. If the server exits or is killed, parsing children exit and a supervisor stops the browser and deletes its temporary profile. If the supervisor itself is stopped or force-killed, it or a separate guard process does the same. Each render keeps its profile in a `scuttle-run-*` folder in the temporary directory, readable only by your user. If a folder is left behind, a later server start with the same temporary directory tries to remove it in the background. It does so only if the folder is yours, still private, has its lock file, and the lock, held by the render's supervisor, guard and browser, is free. That a browser's hold on the lock keeps the folder is now tested only with a stand-in browser. Nothing is removed unless the temporary directory itself belongs to you or root and is either not writable by others or has the sticky bit. A crash during removal can leave a folder or an empty `scuttle-lock-*` file that is never removed. The server never ends a process to do this. Closing the DevTools pipe also makes headless Chromium exit. Leftover removal was tested on macOS and, with the earlier rendering method, in an arm64 Linux container. With the current method, a real headless shell that lost its supervisor and guard was checked on macOS to exit and then have its folder removed.

Cleanup does not cover everything:

- Force-killing the supervisor and its guard together, for example with `pkill -9 scuttle-mcp`, closes the DevTools pipe. In a macOS test, the real headless shell then exited; other browsers may keep running, and the server does not end them. A folder is kept while a process holds its lock, which was tested with a stand-in browser, and a later server start can remove it once nothing does.
- A process that leaves the browser's process group may keep running. It is not guaranteed to be found or ended, and its folder may be removed while it still runs: normal cleanup removes the folder without checking the lock, and only the startup removal of leftovers respects it. Full containment is not promised.

At most 8 `web_fetch` and `pdf_page` requests are in progress at once. Up to 32 more wait for a turn before downloading, and further calls are refused with `Too many requests are waiting`. Requests in progress may also wait for one of the child process slots. `web_search` has its own cap: 4 searches in progress and 32 waiting. Each can hold a reply of up to 20 MB, which can take many times that once parsed (not measured). Neither cap covers finished replies waiting to be sent: from the code, a client that reads replies slowly or not at all can make the server's memory grow without limit. Chromium has a time limit but no memory limit.

## Web search

`web_search` sends queries to your SearXNG instance, which forwards them to third-party search engines.

- Those engines see your queries and, unless you route SearXNG otherwise, your network address.
- Many SearXNG engines read search websites rather than official APIs. Engines may block them, show CAPTCHAs, or forbid this in their rules. Check the rules of the engines you enable.
- As far as we understand, SearXNG sends browser-like request headers to some engines; this was not verified. This project adds no settings intended to get around blocking.
- Result titles, snippets and links are untrusted.

## Known gaps

- On-link ranges known only from routing tables are not blocked automatically, for example a prefix wider than the interface netmask, other subnets of your delegated IPv6 prefix, or VPN routes. Your router's public (WAN) address may also be reachable. Add known ones to `SCUTTLE_MCP_BLOCK`.
- A blocked request fails with a message saying the address is local, private or block-listed. An agent can use this to learn that a name resolves to such an address.
- A process that leaves the browser's process group may keep running. It is not guaranteed to be found or ended, and its folder may be removed while it still runs: normal cleanup removes the folder without checking the lock, and only the startup removal of leftovers respects it. Full containment is not promised.
- Browser DNS and bypass checks rely on test listeners and on what Chromium logs. They don't capture network traffic.
- Some cloud platform services use addresses outside the reserved ranges, so they count as public. For example, Microsoft describes Azure's [`168.63.129.16`](https://learn.microsoft.com/en-us/azure/virtual-network/what-is-ip-address-168-63-129-16) as a virtual public IP address for Azure platform resources, including DNS and the virtual machine agent's endpoint. On an Azure virtual machine, add it to `SCUTTLE_MCP_BLOCK`. Other providers were not surveyed.
- DNS lookups for direct fetches have 8 slots that public renders cannot use. Public renders share another 8, and each render's proxy can hold at most 4, counting lookups it has stopped waiting for. A render's own slow or unanswered names can therefore make its other resources fail: time spent waiting for one of those 4 places counts toward the 10-second lookup limit. An IP address requested through that proxy is checked without a lookup and takes no slot. A lookup keeps its slot until the system resolver returns, even after the server stops waiting at 10 seconds or the render ends. The server sets no upper limit on that time. Slow names left by earlier renders can therefore make later renders' lookups fail for a while, and two renders' worth is enough to fill all 8 render slots. Slow names in fetched URLs, including redirects, can do the same to later direct fetches.
- There has been no human security audit. AI agent reviews were run during development. One on 2026-11-29 read the server code as it then stood, including the browser proxy, without running it. Features added since, including the new renderer in 0.3.0, came after that review, and none since has covered the whole server.
- Linux: CI runs the tests on x86_64 Ubuntu 24.04 with Playwright's headless shell. On that runner, the browser could not start its sandbox under Ubuntu's [AppArmor restriction](troubleshooting.md#rendering-fails-on-ubuntu-2310-or-later), so CI turns the restriction off on its temporary machine before the tests. Rendering with the restriction on, including with an AppArmor profile for the browser, has not been tested. An earlier version of the tests also passed in an arm64 Ubuntu 24.04 container.

### Not covered by tests

- Ignoring macOS system proxy settings (only proxy environment variables are tested).
- How rendering behaves when a full Chromium or Chrome automatically upgrades an `http` page to `https`. The server leaves that upgrade on.
- A navigation that moves a render to another browser process. A followed page on another site was recorded with the headless shell, but it did not appear to put sites in separate processes.
- All possible DNS leaks and proxy bypasses, including blocked public traffic that avoids the proxy.
- Real router loop-back and company VPN routes.
- Escaped helper processes from real Chromium builds (a stand-in is used).
- Process IDs being reused by the operating system.
- Run folders owned by a real second user (the ownership check is substituted).
- The proxy really running out of file descriptors (accept errors are injected).
- Keeping the proxy port with real Chromium, or when the server or supervisor is killed (a stand-in covers cancellation, timeout and oversized output).
