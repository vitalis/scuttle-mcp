# Changelog

## 0.1.1

- The server now tells MCP clients that it is `scuttle-mcp`, with its own version. 0.1.0 reported the name and version of the MCP library it uses (`rmcp` 3.11.0).
- The User-Agent of web requests now follows the server's version.
- The installer no longer shows a progress table while it downloads. Errors and retry warnings still show.

## 0.1.0

First release.

- Tools: `web_fetch` reads web pages, text files, PDFs and images, and can run a page's JavaScript in headless Chromium. `pdf_page` returns one PDF page as an image. `web_search` queries your own SearXNG instance.
- Requests to local and reserved addresses are refused. See [Security](https://github.com/vitalis/scuttle-mcp/blob/v0.1.0/docs/security.md) for the protections and their known gaps.
- `--version` and `-v` print the version.
