# Changelog

## Unreleased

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
