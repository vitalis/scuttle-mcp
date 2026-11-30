# Changelog

## Unreleased

- **Breaking: `web_fetch` now returns up to 10,000 characters by default**, down from 20,000, so that results are more likely to fit a client's output limit. Set `max_length` (1 to 100,000) to change this.
- **Breaking: with `render_js`, a requested page that is refused or cannot be loaded is now a tool error**, worded as for a direct fetch. Before, the refusal could come back as page text. This also covers pages reached by a redirect or by a script or meta navigation that is followed.
- Rendered results now give the HTTP `status` and the final `url`, and have new `settled` and `blocked_requests` fields. `blocked_requests` counts the proxy's own refusals, without naming hosts.
- Relative links on rendered pages now resolve against the final URL, as on pages that are not rendered.
- Navigations that happen after the first snapshot are now followed, for up to 30 seconds of page time after each load. If a limit ends the render before the page settles, the result has `settled: false` and a `note`, or the call fails. Busy pages can take longer and make more requests.
- If the first document has not finished loading about 15 seconds into a render, rendering goes on with it if its HTML has been parsed, and can report `settled: true`; otherwise the call fails with `The browser took too long`. At most 20 dialogs are handled per render.
- A rendered `url` over 4096 bytes is reported as only its origin or scheme, with `url_shortened: true`.
- New errors for downloads, pages that fail to load, oversized rendered pages and pages that make too many requests. A render is limited to 1,000 requests.
- The browser is now driven over a DevTools pipe instead of printing the page with `--dump-dom`. No network debugging port is opened. New windows and the back/forward cache are turned off.

## 0.2.0

- **Breaking: `web_fetch` text results have a new shape.** Instead of one JSON object, a result is now two text blocks: a JSON description (`url`, `status`, `kind`, `start_index`, `returned_chars`, `total_chars`, `next_index`), then the text itself, unescaped. The `content` and `truncated` fields are gone: the text is the second block, and there is more of it when `next_index` is not `null`. If there is no text, there is no second block. For a PDF without extractable text, the advice to use `pdf_page` moved from `content` to a `note` field in the description. Image, `pdf_page` and `web_search` results have not changed.
- **Breaking: `web_fetch` now returns up to 20,000 characters by default**, down from 100,000. Set `max_length` (1 to 100,000) to change this.
- `web_fetch` can now read all of a page's converted text, a window at a time, with the new `start_index` and `max_length` parameters. Before, anything past 100,000 characters, often including a long page's list of link targets, could not be read at all. Each call fetches, and with `render_js` renders, the page again.

## 0.1.2

- Link targets in HTML footnotes are no longer wrapped.
- HTML from pages without tables is no longer wrapped at 100 columns. Paragraphs, headings and list items are no longer broken to fit, and words, URLs and preformatted lines, including rendered plain text, are no longer split. Pages with tables are still wrapped at 100 columns, so long words and lines on them can still be split.
- Relative links are now printed as absolute URLs, following `<base href>`. For rendered pages, where the URL after redirects is not known, this happens only if the page has an absolute `<base href>`; otherwise links are left as written.
- Deeply nested pages that failed with `Could not read the HTML page` can now be converted.
- `Unsupported response content type` now names the media type received, if it is short and well formed.
- `web_fetch` now decides whether a response is text, and whether it is HTML, from its media type instead of looking for `json`, `xml`, `xhtml` or `html` anywhere in `Content-Type`. Word, PowerPoint and Excel files (`.docx`, `.pptx`, `.xlsx`) sent with their Office types are now refused instead of being returned as unreadable text. Other types that only mention those words, including in a parameter, are also refused unless they are `text/*`, and only HTML and XHTML types are converted from HTML.

## 0.1.1

- The server now tells MCP clients that it is `scuttle-mcp`, with its own version. 0.1.0 reported the name and version of the MCP library it uses (`rmcp` 3.11.0).
- The User-Agent of web requests now follows the server's version.
- The installer no longer shows a progress table while it downloads. Errors and retry warnings still show.

## 0.1.0

First release.

- Tools: `web_fetch` reads web pages, text files, PDFs and images, and can run a page's JavaScript in headless Chromium. `pdf_page` returns one PDF page as an image. `web_search` queries your own SearXNG instance.
- Requests to local and reserved addresses are refused. See [Security](https://github.com/vitalis/scuttle-mcp/blob/v0.1.0/docs/security.md) for the protections and their known gaps.
- `--version` and `-v` print the version.
