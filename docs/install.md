# Installing

The release has a build for macOS on Apple silicon (`aarch64-apple-darwin`). On other platforms, [build from source](#building-from-source). On Linux, CI runs the tests on x86_64 Ubuntu 24.04; for `render_js`, see [Rendering fails on Ubuntu 23.10 or later](troubleshooting.md#rendering-fails-on-ubuntu-2310-or-later). Other distributions are untested. Windows is unsupported.

## Installer

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/vitalis/scuttle-mcp/releases/download/v0.3.0/scuttle-mcp-installer.sh | sh
```

Or download, verify, then run. The check needs a recent [GitHub CLI](https://cli.github.com):

```sh
curl --proto '=https' --tlsv1.2 -fsSL -o scuttle-mcp-installer.sh https://github.com/vitalis/scuttle-mcp/releases/download/v0.3.0/scuttle-mcp-installer.sh &&
gh release verify-asset v0.3.0 scuttle-mcp-installer.sh -R vitalis/scuttle-mcp &&
sh scuttle-mcp-installer.sh
```

The `&&` stops the installer from running if a step before it fails.

The installer:

- downloads the archive over HTTPS, and checks its SHA-256 and its contents before installing;
- puts `scuttle-mcp` in `~/.local/bin`, after checking that it runs and reports the expected version;
- replaces an old copy in one step, and leaves it alone if anything fails;
- never uses `sudo`, refuses to run as root, and never edits shell profiles. If the directory is not on your `PATH`, it says so;
- does not download Chromium. Only `render_js` needs it: see [headless Chromium](configuration.md#headless-chromium).

It needs `id`, `curl`, `tar`, `mktemp`, `uname` and either `sha256sum` or `shasum`. Uninstalling needs `id`, `grep` and `od`.

Then add the server to your MCP client by its absolute path. For Claude Code:

```sh
claude mcp add --scope user scuttle -- "$HOME/.local/bin/scuttle-mcp"
claude mcp list
```

### Another directory

Use `--dir DIR`, or set `SCUTTLE_MCP_INSTALL_DIR`. `--dir` wins. Through a pipe, pass options after `sh -s --`:

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://github.com/vitalis/scuttle-mcp/releases/download/v0.3.0/scuttle-mcp-installer.sh | sh -s -- --dir "$HOME/bin"
```

With a downloaded copy: `sh scuttle-mcp-installer.sh --dir "$HOME/bin"`. Use the same directory in the `claude mcp add` command. `--help` lists the options.

### Upgrade

Run the installer of the newer release, with the same directory. It replaces the server. Running the same version again reinstalls it. Your MCP client's entry keeps working.

### Uninstall

With a downloaded copy of the installer:

```sh
sh scuttle-mcp-installer.sh --uninstall
claude mcp remove scuttle
```

Add `--dir DIR` if you installed elsewhere. It removes `scuttle-mcp` only if that is a regular file, not a link, that starts like an arm64 macOS executable and holds the marker that every `scuttle-mcp` server carries. So a script, a wrapper or a note of that name stays, even if it mentions the marker: delete it yourself if you mean to. It reads the file and never runs it. These checks don't prove who made the file: another arm64 program that holds the marker would be removed too.

## Verifying downloads

The one-line command runs the installer without checking it. The installer checks the archive against a hash written into it, but both come from the same release: whoever can publish a release controls both. Immutable releases stop changes only after publication. To check a file against something outside it, download it, verify it, then use it. Nothing here shows that the source code or its dependencies are safe.

The [release](https://github.com/vitalis/scuttle-mcp/releases/tag/v0.3.0) holds the archive, the installer and `SHA256SUMS`. The commands below use the archive. They work the same way with the installer.

### Provenance

The strongest check: the file was built by this repository's release workflow at the tag.

```sh
gh attestation verify scuttle-mcp-v0.3.0-aarch64-apple-darwin.tar.gz --repo vitalis/scuttle-mcp --signer-workflow vitalis/scuttle-mcp/.github/workflows/release.yml --source-ref refs/tags/v0.3.0 --deny-self-hosted-runners
```

`SHA256SUMS` itself has no provenance attestation. Verify the archive or the installer.

### Release integrity

The release is immutable, and your file matches it:

```sh
gh release verify v0.3.0 -R vitalis/scuttle-mcp
gh release verify-asset v0.3.0 scuttle-mcp-v0.3.0-aarch64-apple-darwin.tar.gz -R vitalis/scuttle-mcp
```

### Checksum only

This catches a damaged download. It does not catch tampering, as `SHA256SUMS` comes from the same place as the file. With both files in the current directory:

```sh
grep ' scuttle-mcp-v0.3.0-aarch64-apple-darwin.tar.gz$' SHA256SUMS | shasum -a 256 -c -
```

## Building from source

You need Rust 1.100 or newer. The commands were tested with Rust 1.100.1.

```sh
git clone https://github.com/vitalis/scuttle-mcp.git
cd scuttle-mcp
cargo build --release --locked
claude mcp add --scope user scuttle -- "$PWD/target/release/scuttle-mcp"
```

If a `scuttle` entry exists already, run `claude mcp remove scuttle` first.
