# Changelog

## 0.1.0

First release.

- Tools: `web_fetch` reads web pages, text files, PDFs and images, and can run a page's JavaScript in headless Chromium. `pdf_page` returns one PDF page as an image. `web_search` queries your own SearXNG instance.
- Requests to local and reserved addresses are refused. See [Security](https://github.com/vitalis/scuttle-mcp/blob/v0.1.0/docs/security.md) for the protections and their known gaps.
- `--version` and `-v` print the version.
