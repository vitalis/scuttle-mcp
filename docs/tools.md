# Tools

A failed call returns an MCP tool result with `isError: true` and a short message. Content from the web is untrusted.

URLs must use `http` or `https` and must not contain a user name or password.

## web_search

| Parameter | Type | Required | Rules |
|---|---|---|---|
| `query` | string | yes | 1 to 2000 characters after trimming spaces |
| `max_results` | integer | no | 1 to 10; default 5 |

Returns one text block containing a JSON array:

```json
[{"title": "…", "url": "https://…", "snippet": "…"}]
```

Titles are cut at 500 characters and snippets at 1200. URLs are returned in normalized form. Results without a usable HTTP or HTTPS URL, or with one over 4096 bytes, are dropped before the limit applies. An empty array means no usable results; it does not show whether the search engines answered.

| Message | Meaning |
|---|---|
| `Search query must contain 1 to 2000 characters` | Bad `query` |
| `max_results must be between 1 and 10` | Bad `max_results` |
| `Could not reach the search service` | No answer from the configured endpoint, or too many redirects |
| `The search service redirected to another origin` | A redirect changed the configured endpoint's scheme, host or port. If the endpoint itself redirects, for example from `http` to `https`, set `SCUTTLE_MCP_SEARCH_URL` to the final address |
| `Search service returned HTTP <code>` | Often 403 when JSON output is not enabled |
| `Search service returned invalid JSON` | The endpoint did not return JSON |
| `Search service returned an invalid result list` | The JSON has no `results` array |
| `Response exceeds the size limit` | The search reply was over 20 MB |
| `Could not read the response` | The search reply broke off or timed out |
| `Too many requests are waiting` | 4 searches are in progress and 32 more are waiting; try again later |
| `The request was cancelled` | The client cancelled the call |

## web_fetch

| Parameter | Type | Required | Rules |
|---|---|---|---|
| `url` | string | yes | Page, document or image URL |
| `render_js` | boolean | no | Default `false`. Runs the page in headless Chromium first. |

### Text output

HTML, other text, JSON, XML and PDF text come back as one text block containing:

```json
{"url": "https://…", "status": 200, "kind": "text", "content": "…", "truncated": false}
```

| Field | Meaning |
|---|---|
| `url` | Final URL after redirects. For rendered pages, the requested URL. |
| `status` | HTTP status, or `null` for rendered pages |
| `kind` | `text`, `pdf` or `rendered_html` |
| `content` | Up to 100,000 characters |
| `truncated` | `true` if content was cut |

An HTTP error status such as 404 is **not** a tool error here: the body is returned with its status. A PDF without extractable text says to use `pdf_page`. There is no OCR.

### HTML as text

`web_fetch` converts a response to this form if its media type is `text/html`, `text/xhtml`, `text/xhtml+xml`, `text/html-sandboxed`, `text/x-server-parsed-html`, `text/vnd.turbo-stream.html`, `application/xhtml+xml`, `application/xhtml`, `application/x-xhtml+xml` or `application/vnd.wap.xhtml+xml`. Other textual responses are returned as written. Parameters do not count.

A page without tables is not wrapped. A paragraph, heading or list item is not broken to fit a width, so a line can be very long, and words, URLs and preformatted lines, including rendered plain text, are not split.

A page with any table, including one used only for layout, is wrapped at 100 columns. On such a page, words, URLs and preformatted lines that do not fit are split, both inside and outside tables.

Link targets are listed as numbered footnotes at the end. The server does not wrap them on either kind of page, but a carriage return or a line separator (U+2028) in a link that is not normalized or resolved can still break its footnote.

For pages that are not rendered, relative links are made absolute against the page's first `<base href>`, ignoring any inside `<noscript>`, or else against the final URL after redirects.

For rendered pages, the final URL is not available. Relative links are made absolute only if that first `<base href>` is itself absolute, such as `https://example.com/docs/`. A relative or protocol-relative base (`docs/`, `//example.com/`), an `http` or `https` base without `//`, and a base that cannot carry relative paths (such as `mailto:`, `data:` or `javascript:`) do not count. Without an absolute base, every link is printed as written.

A link target that is printed as written has any line feed shown as a space, whether or not links are being resolved. Where links are being resolved, absolute links, including `mailto:`, `javascript:` and `data:` links, are printed that way. The exception is that `http` and `https` links containing spaces or control characters are normalized.

A link stays as written if it cannot be resolved, or if it or its result is over 4096 bytes. All links stay as written if the base is over 4096 bytes. For pages that are not rendered, this also applies if the page's URL is over 4096 bytes. Each page has 2,000,000 bytes for resolving or normalizing links, counting the base and the link on each attempt; later links stay as written.

### Image output

PNG, JPEG, GIF and WebP are recognized from their first bytes. The result has a text block with the URL and status, then an MCP image block.

### Rendered pages

With `render_js: true`, Chromium loads the page and the server converts the resulting HTML to text. The HTTP status and final redirected URL are not available, so relative links are made absolute only if the page has an absolute `<base href>`; otherwise they are left as written. See [HTML as text](#html-as-text). Chromium gets a 10-second virtual time budget. Pages that need clicks or a sign-in will not work.

Every render goes through a filtering proxy. It serves at most 64 connections at once, drops a request header not completed within 10 seconds, and tries at most 8 addresses for a name. Some replies that a browser may accept, such as a status line with two spaces, `ICY` or HTTP/0.9, come back as a 502. The proxy handles one plain-HTTP request per connection and does not relay plain-HTTP connection upgrades. WebSockets go through a tunnel to a checked address. A browser rule is meant to stop WebRTC in a rendered page from resolving hostnames; this was tested with `localhost` only.

With `SCUTTLE_MCP_LOCAL_RENDER=1`, a `localhost`, `127.0.0.1` or `[::1]` URL can be rendered; without it, the call is refused. Such a page can load **only** from those three hosts, so public scripts, fonts and APIs are blocked. See [Security](security.md#rendering-local-pages).

If the browser's request is blocked, for example because a hostname resolves to a private or block-listed address, the block message may come back as page content instead of an error. The proxy answers a failed or timed-out hostname lookup with `Could not fetch the page`. For a plain-HTTP request, that may come back as page content in the same way.

### Errors

| Message | Meaning |
|---|---|
| `Invalid URL` / `URL must be HTTP or HTTPS and must not contain credentials` | Bad `url` |
| `Blocked a local, private or block-listed address. …` | See [Security](security.md) |
| `Could not fetch the page` | Network failure, timeout or too many redirects |
| `Could not read the response` | The response broke off |
| `Response exceeds the size limit` | Over 20 MB |
| `Unsupported response content type <type> (HTTP <code>)` / `Unsupported response content type (HTTP <code>)` | Not text, PDF or a supported image. Text means `text/*`, JSON (including JSON Lines) and XML types, including any type ending in `+json`, `+json-seq` or `+xml`, and XHTML. This is decided by the media type, not its parameters. The media type is named, in lower case and without parameters, only if it is a well-formed `type/subtype` of at most 100 characters |
| `HTML page took too long to convert` / `… needs too much memory to convert` / `Could not read the HTML page` | HTML conversion failed |
| `PDF text extraction took too long; …`, `… needs too much memory; …`, `Could not extract PDF text; …` | Try `pdf_page` |
| `No headless browser found. …` | See [Chromium setup](configuration.md#headless-chromium) |
| `SCUTTLE_MCP_BROWSER is not valid Unicode` | The variable's value is not valid text. No other browser is tried |
| `Could not start the browser` / `The browser failed` / `The browser took too long` / `Browser output exceeds the size limit` | Rendering failed |
| `Could not start the browser filtering proxy` | The local proxy could not start |
| `The request was cancelled` | The client cancelled the call |
| `Too many requests are waiting` | 8 requests are in progress and 32 more are waiting; try again later |

## pdf_page

| Parameter | Type | Required | Rules |
|---|---|---|---|
| `url` | string | yes | PDF URL |
| `page` | integer | yes | 1 to 10000, counting from 1 |

Returns a text block naming the page and requested URL, then a PNG image whose longer side is scaled to about 1600 pixels. Unlike `web_fetch`, a non-success HTTP status is an error.

Besides the URL and block messages above:

| Message |
|---|
| `page must be between 1 and 10000` |
| `Could not fetch the PDF` |
| `PDF request returned HTTP <code>` |
| `The response is not a PDF document` |
| `Could not read the response` / `Response exceeds the size limit` |
| `Could not open the PDF document` |
| `PDF page number is out of range` |
| `PDF page dimensions are invalid` / `Could not encode the PDF page image` |
| `PDF page took too long to render` / `PDF page needs too much memory to render` / `PDF page rendering failed` |
| `Too many requests are waiting` |
| `The request was cancelled` |

## Limits

| Limit | Value |
|---|---|
| Download size | 20 MB |
| Returned text | 100,000 characters |
| Resolving relative links | 2,000,000 bytes per page |
| HTTP request, including the body | 30 seconds |
| Redirects (HTTP requests made by the server) | 5 |
| HTML to text | 5 seconds, 1 GiB |
| PDF text extraction | 20 seconds, 1 GiB |
| PDF page rendering | 20 seconds, 1 GiB |
| Browser render | 30 seconds; no memory limit |
| Parsing and browser child processes running at once | 2; further jobs wait, and waiting does not count toward their time limit |
| `web_fetch` and `pdf_page` requests in progress at once | 8; up to 32 more wait before downloading, and further calls are refused |
| `web_search` requests in progress at once | 4; up to 32 more wait, and further calls are refused. Waiting does not count toward the 30-second HTTP limit |

The memory limit counts the child's heap allocations. It is not a cap on total process memory. Large, dense HTML can hit it: an 8 MB test page was refused.
