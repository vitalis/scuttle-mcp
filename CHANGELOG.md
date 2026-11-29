# Changelog

## Unreleased

- Link targets in HTML footnotes are no longer wrapped.
- On pages without tables, words, URLs and preformatted lines, including rendered plain text, are no longer cut at 100 columns. A page with a longer one is now wider. Pages with tables are still wrapped at 100 columns, so long words and lines on them can still be split.
- Relative links are now printed as absolute URLs, following `<base href>`. For rendered pages they are resolved against the requested URL, even if the page redirected.
- Deeply nested pages that failed with `Could not read the HTML page` can now be converted.
- `Unsupported response content type` now names the media type received, if it is short and well formed.

## 0.1.1

- The server now tells MCP clients that it is `scuttle-mcp`, with its own version. 0.1.0 reported the name and version of the MCP library it uses (`rmcp` 3.11.0).
- The User-Agent of web requests now follows the server's version.
- The installer no longer shows a progress table while it downloads. Errors and retry warnings still show.

## 0.1.0

First release.

- Tools: `web_fetch` reads web pages, text files, PDFs and images, and can run a page's JavaScript in headless Chromium. `pdf_page` returns one PDF page as an image. `web_search` queries your own SearXNG instance.
- Requests to local and reserved addresses are refused. See [Security](https://github.com/vitalis/scuttle-mcp/blob/v0.1.0/docs/security.md) for the protections and their known gaps.
- `--version` and `-v` print the version.
