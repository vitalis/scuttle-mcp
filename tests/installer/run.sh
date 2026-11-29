#!/bin/sh
# Tests the installer. Real archives are made by package.sh and assemble.sh from a stub
# server, and the rendered installer runs under each shell. Every run has an empty
# environment, with HOME, TMPDIR and the install directory inside a temporary directory,
# and a `curl` shim that never uses the network.
#
# usage: run.sh [SHELL...]   (default: /bin/sh and dash)
set -u

repo=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd) || exit 1
shims=$repo/tests/installer/shims
if [ $# -eq 0 ]; then
  dash=$(command -v dash) || {
    echo "dash is required" >&2
    exit 1
  }
  set -- /bin/sh "$dash"
fi

created=$(mktemp -d "${TMPDIR:-/tmp}/scuttle-installer-test.XXXXXX") || exit 1
work=$(CDPATH='' cd -- "$created" && pwd -P) || exit 1
trap 'chmod -R u+w "$work" 2>/dev/null; rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

cases=0
failures=0
target=aarch64-apple-darwin
safe_path=/usr/bin:/bin:/usr/sbin:/sbin

die() {
  echo "installer tests: $1" >&2
  exit 1
}

# What the server holds, by which --uninstall knows it.
marker=scuttle-mcp:installed-server:v1

# stub FILE VERSION: a server that only answers --version.
stub() {
  # The stub, not this script, expands $1.
  # shellcheck disable=SC2016
  printf '#!/bin/sh\n# %s\n[ "$1" = --version ] && echo "scuttle-mcp %s"\n' "$marker" "$2" >"$1"
  chmod 755 "$1"
}

# The first 16 bytes of a thin 64-bit Mach-O executable for arm64, which is what a
# released server is: the magic number, the CPU type and subtype, and the file type.
arm64_executable='\317\372\355\376\014\000\000\001\000\000\000\000\002\000\000\000'

# native FILE [HEADER]: a file that starts like a server and holds the marker. Nothing
# can run it as a program. A shell that ran it as a script would leave `ran` behind.
native() {
  # shellcheck disable=SC2059 # The header is written as the escapes printf reads.
  printf "${2-$arm64_executable}" >"$1"
  printf '\ntouch "%s/ran"\n%s\n' "$case_dir" "$marker" >>"$1"
  chmod 755 "$1"
}

# release DIR VERSION [STUB-VERSION]: the files of a release.
release() {
  mkdir -p "$1"
  stub "$work/stub" "${3:-$2}"
  # macOS metadata on the binary must not reach the archive.
  ! command -v xattr >/dev/null || xattr -w com.example.test 1 "$work/stub"
  sh "$repo/scripts/release/package.sh" "$work/stub" "$2" "$target" "$1" >/dev/null ||
    die "package.sh failed"
  assemble "$1" "$2"
}

assemble() {
  sh "$repo/scripts/release/assemble.sh" "$1" "$2" vitalis/scuttle-mcp >/dev/null ||
    die "assemble.sh failed"
}

# crafted DIR KIND: a release of 1.2.3 whose archive is wrong in one way. Its hash is
# the one in the installer, so only the installer's look at the contents can refuse it.
# Anything an archive could write outside its directory stays under $work.
crafted() {
  mkdir -p "$1"
  python3 -I - "$1/scuttle-mcp-v1.2.3-$target.tar.gz" "$2" "$work/escaped" <<'PYTHON' ||
import io, sys, tarfile

path, kind, outside = sys.argv[1:]
top = "scuttle-mcp-v1.2.3-aarch64-apple-darwin"
server = b'#!/bin/sh\necho "scuttle-mcp 1.2.3"\n'
with tarfile.open(path, "w:gz", format=tarfile.USTAR_FORMAT) as archive:
    def add(name, data=server, link=None):
        info = tarfile.TarInfo(name)
        info.mode = 0o755
        if link is None:
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
        else:
            info.type, info.linkname = tarfile.SYMTYPE, link
            archive.addfile(info)

    if kind == "symlink":
        add(f"{top}/real")
        add(f"{top}/scuttle-mcp", link="real")
    elif kind == "no-binary":
        add(f"{top}/README.md")
    else:
        add(f"{top}/scuttle-mcp")
        add({"dotdot": f"{top}/../../escaped", "absolute": outside,
             "outside": "other-directory/file"}[kind])
PYTHON
    die "cannot craft the $2 archive"
  assemble "$1" 1.2.3
}

release "$work/good" 1.2.3
release "$work/newer" 1.2.4
release "$work/mismatch" 1.2.3 9.9.9
for kind in dotdot absolute outside symlink no-binary; do
  crafted "$work/$kind" "$kind"
done
archive=scuttle-mcp-v1.2.3-$target.tar.gz
# The download is damaged: one byte more than what was hashed.
cp -R "$work/good" "$work/wrong-hash"
printf 'x' >>"$work/wrong-hash/$archive"
# The download is cut short.
cp -R "$work/good" "$work/cut-download"
size=$(wc -c <"$work/good/$archive" | tr -d ' ')
head -c $((size / 2)) "$work/good/$archive" >"$work/cut-download/$archive"
# The published archive itself is cut short, so its hash matches.
cp -R "$work/cut-download" "$work/cut-archive"
assemble "$work/cut-archive" 1.2.3
mkdir "$work/no-assets"
cp "$work/good/scuttle-mcp-installer.sh" "$work/no-assets/"

# The tools the installer may use, for the cases that must not find any other.
mkdir "$work/tools"
for tool in tar gzip mktemp mkdir rmdir rm cp mv chmod cat grep od; do
  path=$(PATH=$safe_path command -v "$tool") || die "$tool is missing"
  ln -s "$path" "$work/tools/$tool"
done
for shim in curl uname sysctl id; do
  ln -s "$shims/$shim" "$work/tools/$shim"
done

# A directory's names, types, modes, link targets and contents.
listing() {
  if [ ! -e "$1" ]; then
    echo absent
    return
  fi
  python3 -I - "$1" <<'PYTHON'
import hashlib, os, stat, sys

def show(path):
    mode = os.lstat(path).st_mode
    if stat.S_ISLNK(mode):
        data = os.readlink(path)
    elif stat.S_ISREG(mode):
        with open(path, "rb") as file:
            data = hashlib.sha256(file.read()).hexdigest()
    else:
        data = ""
    print(os.path.relpath(path, sys.argv[1]), oct(mode), data)
    if stat.S_ISDIR(mode):
        for name in sorted(os.listdir(path)):
            show(os.path.join(path, name))

show(sys.argv[1])
PYTHON
}

report() {
  failures=$((failures + 1))
  printf 'FAIL [%s] %s: %s\n' "${shell##*/}" "$label" "$1"
  sed 's/^/    /' "$case_dir/output"
}

# new_case LABEL: fresh directories. `dir` already holds an old server and another file.
new_case() {
  label=$1
  cases=$((cases + 1))
  case_dir=$work/case-$cases
  home=$case_dir/home dir=$case_dir/bin tmp=$case_dir/tmp
  mkdir -p "$home" "$dir" "$tmp"
  stub "$dir/scuttle-mcp" 1.0.0
  echo keep >"$dir/unrelated"
  : >"$case_dir/output"
}

# installer ASSETS [NAME=VALUE...] -- ARGS...: runs ASSETS' installer, or $script.
installer() {
  assets=$1
  shift
  settings=
  while [ "$1" != -- ]; do
    settings="$settings $1"
    shift
  done
  shift
  # The settings hold no spaces, except through $work, which `mktemp` made without any.
  # shellcheck disable=SC2086
  env -i HOME="$home" TMPDIR="$tmp" PATH="$shims:$safe_path" SHIM_ASSET_DIR="$assets" \
    SHIM_LOG="$case_dir/curl.log" SHIM_UNAME_S=Darwin SHIM_UNAME_M=arm64 SHIM_UID=501 \
    $settings "$shell" "${script:-$assets/scuttle-mcp-installer.sh}" "$@" \
    >"$case_dir/output" 2>&1 </dev/null
  status=$?
}

leftovers() {
  find "$tmp" -name 'scuttle-mcp-install.*'
  find "$case_dir" -name '.scuttle-mcp.tmp.*'
}

# refused TEXT ASSETS [NAME=VALUE...] -- ARGS...: the run fails saying TEXT, leaves the
# directories as they were and leaves nothing temporary behind.
refused() {
  text=$1
  shift
  before=$(listing "$dir"; listing "$home")
  installer "$@"
  if [ "$status" -eq 0 ]; then
    report "exit 0, expected a failure"
  elif ! grep -qF -- "$text" "$case_dir/output"; then
    report "failed without saying: $text"
  elif [ "$(listing "$dir"; listing "$home")" != "$before" ]; then
    report "the install directory or HOME changed"
  elif [ -n "$(leftovers)" ]; then
    report "left temporary files: $(leftovers)"
  elif [ -e "$work/escaped" ]; then
    report "the archive wrote outside its directory"
  fi
}

# succeeds TEXT ASSETS [NAME=VALUE...] -- ARGS...
succeeds() {
  text=$1
  shift
  installer "$@"
  if [ "$status" -ne 0 ]; then
    report "exit $status, expected success"
  elif ! grep -qF -- "$text" "$case_dir/output"; then
    report "succeeded without saying: $text"
  elif [ -n "$(leftovers)" ]; then
    report "left temporary files: $(leftovers)"
  fi
}

# installed DIR VERSION: DIR holds that server, executable.
installed() {
  [ -f "$1/scuttle-mcp" ] && [ ! -L "$1/scuttle-mcp" ] &&
    [ "$("$1/scuttle-mcp" --version)" = "scuttle-mcp $2" ] ||
    report "$1/scuttle-mcp is not version $2"
}

for shell in "$@"; do
  script=
  good=$work/good

  new_case "the rendered installer parses"
  "$shell" -n "$good/scuttle-mcp-installer.sh" >"$case_dir/output" 2>&1 || report "syntax"
  if command -v shellcheck >/dev/null; then
    shellcheck "$good/scuttle-mcp-installer.sh" >"$case_dir/output" 2>&1 || report "shellcheck"
  else
    report "shellcheck is missing"
  fi

  new_case "wrong hash"
  refused "SHA-256 mismatch" "$work/wrong-hash" -- --dir "$dir"
  new_case "truncated download"
  refused "SHA-256 mismatch" "$work/cut-download" -- --dir "$dir"
  new_case "truncated archive with its own hash"
  refused "cannot read the archive" "$work/cut-archive" -- --dir "$dir"
  new_case "archive with a .. entry"
  refused "unsafe entry" "$work/dotdot" -- --dir "$dir"
  new_case "archive with an absolute entry"
  refused "unsafe entry" "$work/absolute" -- --dir "$dir"
  new_case "archive with an entry outside its directory"
  refused "unsafe entry" "$work/outside" -- --dir "$dir"
  new_case "symlinked binary"
  refused "not a regular file" "$work/symlink" -- --dir "$dir"
  new_case "archive without the binary"
  refused "not a regular file" "$work/no-binary" -- --dir "$dir"

  new_case "no sha256sum or shasum"
  refused "sha256sum or shasum is required" "$good" "PATH=$work/tools" -- --dir "$dir"
  # The same tools and either one of those install, so only its absence was refused.
  for hasher in sha256sum shasum; do
    new_case "only the allowed tools and $hasher"
    cp -R "$work/tools" "$case_dir/tools"
    path=$(PATH=$safe_path command -v "$hasher") || die "$hasher is missing"
    ln -s "$path" "$case_dir/tools/$hasher"
    succeeds "Installed" "$good" "PATH=$case_dir/tools" -- --dir "$dir"
    installed "$dir" 1.2.3
  done
  for tool in curl tar mktemp uname; do
    new_case "no $tool"
    cp -R "$work/tools" "$case_dir/tools"
    ln -s /usr/bin/shasum "$case_dir/tools/shasum"
    rm "$case_dir/tools/$tool"
    refused "$tool is required" "$good" "PATH=$case_dir/tools" -- --dir "$dir"
  done

  new_case "Linux"
  refused "not yet released for Linux/x86_64" "$good" SHIM_UNAME_S=Linux SHIM_UNAME_M=x86_64 \
    -- --dir "$dir"
  grep -qF "https://github.com/vitalis/scuttle-mcp/blob/v1.2.3/docs/install.md#building-from-source" \
    "$case_dir/output" || report "no way to build from source"
  # The crate name is not ours until the first publish, and this file never changes.
  if grep -qF "cargo install" "$good/scuttle-mcp-installer.sh"; then report "names the crate"; fi
  new_case "Linux on arm64"
  refused "not yet released for Linux/arm64" "$good" SHIM_UNAME_S=Linux -- --dir "$dir"
  new_case "Intel"
  refused "not yet released for Darwin/x86_64" "$good" SHIM_UNAME_M=x86_64 \
    SHIM_PROC_TRANSLATED=0 -- --dir "$dir"
  new_case "root"
  refused "do not run this as root" "$good" SHIM_UID=0 -- --dir "$dir"
  new_case "root uninstall"
  refused "do not run this as root" "$good" SHIM_UID=0 -- --uninstall --dir "$dir"

  new_case "read-only directory"
  chmod 555 "$dir"
  refused "cannot write to" "$good" -- --dir "$dir"
  chmod 755 "$dir"
  new_case "directory that cannot be created"
  chmod 555 "$dir"
  refused "cannot create" "$good" -- --dir "$dir/sub"
  chmod 755 "$dir"
  new_case "a directory where the binary goes"
  rm "$dir/scuttle-mcp"
  mkdir "$dir/scuttle-mcp"
  refused "is a directory" "$good" -- --dir "$dir"
  new_case "version mismatch"
  refused 'expected "scuttle-mcp 1.2.3"' "$work/mismatch" -- --dir "$dir"
  new_case "version mismatch in a new directory"
  refused 'expected "scuttle-mcp 1.2.3"' "$work/mismatch" -- --dir "$case_dir/new"
  [ ! -e "$case_dir/new" ] || report "left the directory it created"
  new_case "download not found"
  refused "download failed" "$work/no-assets" -- --dir "$dir"
  new_case "unknown option"
  refused "unknown option: --force" "$good" -- --dir "$dir" --force
  new_case "--dir without a value"
  refused "--dir needs a directory" "$good" -- --dir
  new_case "empty --dir"
  refused "--dir needs a directory" "$good" -- --dir ""

  new_case "installer cut at 50%"
  size=$(wc -c <"$good/scuttle-mcp-installer.sh" | tr -d ' ')
  script=$case_dir/cut.sh
  head -c $((size / 2)) "$good/scuttle-mcp-installer.sh" >"$script"
  # Each shell words its syntax error differently, so no text is asked for.
  refused "" "$good" -- --dir "$dir"
  [ ! -e "$case_dir/curl.log" ] || report "downloaded something"

  # Cut anywhere before the closing line, it must fail without running anything: at
  # every line end, and at every byte of the last lines. Options are left out of the
  # run, as the worst cut would drop them.
  new_case "installer cut anywhere"
  lines=$(wc -l <"$good/scuttle-mcp-installer.sh" | tr -d ' ')
  script=$case_dir/cut.sh
  before=$(listing "$home")
  cut_failures=
  at=1
  while [ "$at" -lt "$lines" ]; do
    head -n "$at" "$good/scuttle-mcp-installer.sh" >"$script"
    installer "$good" --
    # Before the opening brace there are only comments, which succeed doing nothing.
    if [ "$status" -eq 0 ] && grep -qx '{' "$script"; then cut_failures="$cut_failures line$at"; fi
    at=$((at + 1))
  done
  # One byte less only drops the final newline.
  back=2
  while [ "$back" -le 14 ]; do
    head -c $((size - back)) "$good/scuttle-mcp-installer.sh" >"$script"
    installer "$good" --
    [ "$status" -ne 0 ] || cut_failures="$cut_failures end-$back"
    back=$((back + 1))
  done
  [ -z "$cut_failures" ] || report "succeeded when cut at:$cut_failures"
  [ "$(listing "$home")" = "$before" ] || report "HOME changed"
  [ ! -e "$case_dir/curl.log" ] || report "downloaded something"
  script=

  new_case "fresh install in the default directory"
  succeeds "claude mcp add --scope user scuttle -- '$home/.local/bin/scuttle-mcp'" \
    "$good" --
  installed "$home/.local/bin" 1.2.3
  grep -qF "is not on your PATH" "$case_dir/output" || report "no PATH hint"
  grep -qF "npx playwright install chromium-headless-shell" "$case_dir/output" ||
    report "no Chromium step"
  [ "$(find "$home" -type f | wc -l | tr -d ' ')" = 1 ] || report "wrote other files in HOME"
  base=https://github.com/vitalis/scuttle-mcp/releases/download/v1.2.3
  if ! grep -qF -- "--proto =https --tlsv1.2 -fL --no-progress-meter --retry 3 -o " "$case_dir/curl.log" ||
    ! grep -qF " $base/$archive" "$case_dir/curl.log"; then
    report "curl was not run as designed: $(cat "$case_dir/curl.log")"
  fi

  new_case "reinstall"
  succeeds "Installed" "$good" -- --dir "$dir"
  succeeds "Installed" "$good" -- --dir "$dir"
  installed "$dir" 1.2.3
  [ "$(cat "$dir/unrelated")" = keep ] || report "changed another file"

  new_case "upgrade"
  succeeds "Installed" "$good" -- --dir "$dir"
  succeeds "Installed" "$work/newer" -- --dir "$dir"
  installed "$dir" 1.2.4

  new_case "a link where the binary goes is replaced, not followed"
  mv "$dir/scuttle-mcp" "$case_dir/elsewhere"
  ln -s "$case_dir/elsewhere" "$dir/scuttle-mcp"
  succeeds "Installed" "$good" -- --dir "$dir"
  installed "$dir" 1.2.3
  [ "$("$case_dir/elsewhere" --version)" = "scuttle-mcp 1.0.0" ] || report "followed the link"

  new_case "Rosetta"
  succeeds "Installed" "$good" SHIM_UNAME_M=x86_64 SHIM_PROC_TRANSLATED=1 -- --dir "$dir"
  installed "$dir" 1.2.3

  new_case "SCUTTLE_MCP_INSTALL_DIR"
  succeeds "Installed" "$good" "SCUTTLE_MCP_INSTALL_DIR=$case_dir/from-env" --
  installed "$case_dir/from-env" 1.2.3
  [ ! -e "$home/.local" ] || report "used the default directory too"

  new_case "--dir overrides SCUTTLE_MCP_INSTALL_DIR"
  succeeds "Installed" "$good" "SCUTTLE_MCP_INSTALL_DIR=$case_dir/from-env" -- --dir "$dir"
  installed "$dir" 1.2.3
  [ ! -e "$case_dir/from-env" ] || report "used SCUTTLE_MCP_INSTALL_DIR too"

  new_case "relative --dir with a space"
  # The command printed must hold an absolute path.
  (cd "$case_dir" && installer "$good" "PATH=$shims:$safe_path" -- --dir "a dir" &&
    exit "$status") || report "failed"
  installed "$case_dir/a dir" 1.2.3
  grep -qF -- "-- '$case_dir/a dir/scuttle-mcp'" "$case_dir/output" ||
    report "no absolute path in the command"

  # Pasted into a shell, the printed command must pass the path on as it is, and run
  # nothing that the path spells.
  new_case "the printed command quotes any path"
  hostile="$case_dir/it's \"q\" \$(touch pwned1) \`touch pwned2\` \$HOME ;touch pwned3; \\ d"
  succeeds "Installed" "$good" -- --dir "$case_dir/plain"
  rm -f "$case_dir/curl.log"
  env -i HOME="$home" TMPDIR="$tmp" PATH="$shims:$safe_path" SHIM_ASSET_DIR="$good" \
    SHIM_UNAME_S=Darwin SHIM_UNAME_M=arm64 SHIM_UID=501 \
    "$shell" "$good/scuttle-mcp-installer.sh" --dir "$hostile" >"$case_dir/output" 2>&1 ||
    report "the install failed"
  installed "$hostile" 1.2.3
  printed_command=$(sed -n 's/^  \(claude mcp add .*\)$/\1/p' "$case_dir/output")
  mkdir "$case_dir/paste"
  (cd "$case_dir/paste" && env -i PATH="$safe_path" "$shell" -c \
    "claude() { for last; do :; done; printf '%s' \"\$last\" >../passed; }
$printed_command") >>"$case_dir/output" 2>&1 || report "the printed command failed"
  [ "$(cat "$case_dir/passed" 2>/dev/null)" = "$hostile/scuttle-mcp" ] ||
    report "the command passed on another path: $(cat "$case_dir/passed" 2>/dev/null)"
  [ -z "$(find "$case_dir" -name 'pwned*' -type f)" ] || report "the printed command ran part of the path"

  # The wrapper plants a link where a staging file named after the process would go.
  # `exec` keeps the process number.
  new_case "a link planted in the staging place is not followed"
  echo precious >"$case_dir/victim"
  cat >"$case_dir/plant.sh" <<WRAPPER
ln -s "$case_dir/victim" "$dir/.scuttle-mcp.tmp.\$\$" || exit 1
exec "$shell" "$good/scuttle-mcp-installer.sh" "\$@"
WRAPPER
  script=$case_dir/plant.sh
  installer "$good" -- --dir "$dir"
  script=
  [ "$status" -eq 0 ] || report "exit $status, expected success"
  [ "$(cat "$case_dir/victim")" = precious ] || report "wrote through the planted link"
  installed "$dir" 1.2.3

  new_case "help"
  succeeds "--uninstall" "$good" SHIM_UID=0 -- --help
  [ ! -e "$case_dir/curl.log" ] || report "downloaded something"

  new_case "uninstall"
  native "$dir/scuttle-mcp"
  succeeds "claude mcp remove scuttle" "$good" -- --uninstall --dir "$dir"
  [ ! -e "$dir/scuttle-mcp" ] || report "the binary is still there"
  [ "$(cat "$dir/unrelated")" = keep ] || report "removed another file"
  [ ! -e "$case_dir/curl.log" ] || report "downloaded something"

  # Whatever the file says about itself, --uninstall must never run it.
  new_case "uninstall of an unrelated program does not run it"
  printf '#!/bin/sh\ntouch "%s/ran"\necho "scuttle-mcp 1.0.0"\n' "$case_dir" >"$dir/scuttle-mcp"
  refused "not removing" "$good" -- --uninstall --dir "$dir"
  [ ! -e "$case_dir/ran" ] || report "ran the file"
  # The marker alone is not enough: text that quotes it is not the server.
  new_case "uninstall of a script that holds the marker"
  printf '#!/bin/sh\n# %s\ntouch "%s/ran"\n' "$marker" "$case_dir" >"$dir/scuttle-mcp"
  refused "not removing" "$good" -- --uninstall --dir "$dir"
  [ ! -e "$case_dir/ran" ] || report "ran the file"
  new_case "uninstall of notes that quote the marker"
  printf 'The installer looks for %s.\n' "$marker" >"$dir/scuttle-mcp"
  chmod 644 "$dir/scuttle-mcp"
  refused "not removing" "$good" -- --uninstall --dir "$dir"
  # Native files of other kinds, each with the marker.
  while IFS='|' read -r kind header; do
    new_case "uninstall of $kind"
    native "$dir/scuttle-mcp" "$header"
    refused "not removing" "$good" -- --uninstall --dir "$dir"
    [ ! -e "$case_dir/ran" ] || report "ran the file"
  done <<'HEADERS'
an x86_64 executable|\317\372\355\376\007\000\000\001\003\000\000\000\002\000\000\000
an arm64 library|\317\372\355\376\014\000\000\001\000\000\000\000\006\000\000\000
an arm64 object file|\317\372\355\376\014\000\000\001\000\000\000\000\001\000\000\000
a universal file|\312\376\272\276\000\000\000\002\001\000\000\014\000\000\000\000
a Linux executable|\177ELF\002\001\001\000\000\000\000\000\000\000\000\000
a file cut inside its header|\317\372\355\376\014\000\000\001
HEADERS
  new_case "uninstall of an executable without the marker"
  # shellcheck disable=SC2059 # The header is written as the escapes printf reads.
  printf "$arm64_executable" >"$dir/scuttle-mcp"
  refused "not removing" "$good" -- --uninstall --dir "$dir"
  new_case "uninstall does not run the server"
  native "$dir/scuttle-mcp"
  succeeds "Removed" "$good" -- --uninstall --dir "$dir"
  [ ! -e "$case_dir/ran" ] || report "ran the file"
  [ ! -e "$dir/scuttle-mcp" ] || report "the server is still there"
  new_case "uninstall of a server that cannot run"
  native "$dir/scuttle-mcp"
  chmod 644 "$dir/scuttle-mcp"
  succeeds "Removed" "$good" -- --uninstall --dir "$dir"
  new_case "uninstall of an unrelated file"
  echo "notes" >"$dir/scuttle-mcp"
  chmod 644 "$dir/scuttle-mcp"
  refused "not removing" "$good" -- --uninstall --dir "$dir"
  new_case "uninstall without grep"
  cp -R "$work/tools" "$case_dir/tools"
  rm "$case_dir/tools/grep"
  refused "grep is required" "$good" "PATH=$case_dir/tools" -- --uninstall --dir "$dir"
  new_case "uninstall without od"
  native "$dir/scuttle-mcp"
  cp -R "$work/tools" "$case_dir/tools"
  rm "$case_dir/tools/od"
  refused "od is required" "$good" "PATH=$case_dir/tools" -- --uninstall --dir "$dir"
  new_case "uninstall of a link"
  native "$dir/scuttle-mcp"
  mv "$dir/scuttle-mcp" "$case_dir/elsewhere"
  ln -s "$case_dir/elsewhere" "$dir/scuttle-mcp"
  refused "not removing" "$good" -- --uninstall --dir "$dir"
  new_case "uninstall of nothing"
  rm "$dir/scuttle-mcp"
  refused "is not there" "$good" -- --uninstall --dir "$dir"
done

# What the archive and the checksum file hold.
shell=package label="archive layout" case_dir=$work
cases=$((cases + 1))
python3 -I - "$work/good/$archive" >"$work/output" 2>&1 <<'PYTHON' || report "wrong archive"
import sys, tarfile

top = "scuttle-mcp-v1.2.3-aarch64-apple-darwin"
with tarfile.open(sys.argv[1]) as archive:
    members = archive.getmembers()
found = [(m.name.rstrip("/"), m.mode, m.uid, m.gid, m.uname, m.gname, m.isfile()) for m in members]
wanted = [(top, 0o755, False), (f"{top}/scuttle-mcp", 0o755, True),
          (f"{top}/README.md", 0o644, True), (f"{top}/LICENSE-MIT", 0o644, True),
          (f"{top}/LICENSE-APACHE", 0o644, True)]
expected = [(n, mode, 0, 0, "", "", file) for n, mode, file in wanted]
assert found == expected, found
extended = {k for m in members for k in m.pax_headers if "xattr" in k.lower() or "acl" in k.lower()}
assert not extended, extended
PYTHON
label="SHA256SUMS" cases=$((cases + 1))
(cd "$work/good" && shasum -a 256 -c SHA256SUMS && [ "$(wc -l <SHA256SUMS | tr -d ' ')" = 2 ] &&
  grep -qE "^[0-9a-f]{64}  $archive\$" SHA256SUMS &&
  grep -qE '^[0-9a-f]{64}  scuttle-mcp-installer\.sh$' SHA256SUMS) >"$work/output" 2>&1 ||
  report "wrong checksums"

# Bad input to the release scripts. rejects LABEL TEXT SCRIPT ARGS...
rejects() {
  label=$1 text=$2 script_name=$3
  shift 3
  cases=$((cases + 1))
  if sh "$repo/scripts/release/$script_name" "$@" >"$work/output" 2>&1; then
    report "passed, expected a failure"
  elif ! grep -qF -- "$text" "$work/output"; then
    report "failed without saying: $text"
  fi
}
shell=scripts
stub "$work/stub" 1.2.3
rejects "package: bad version" "bad version" package.sh "$work/stub" v1.2.3 "$target" "$work/out"
rejects "package: bad target" "bad target" package.sh "$work/stub" 1.2.3 '../x' "$work/out"
rejects "package: no binary" "not a file" package.sh "$work/none" 1.2.3 "$target" "$work/out"
mkdir "$work/empty-dist"
rejects "assemble: no archive" "missing file: $archive" assemble.sh "$work/empty-dist" 1.2.3 vitalis/scuttle-mcp
rejects "assemble: other version" "unexpected file: $archive" \
  assemble.sh "$work/good" 1.2.4 vitalis/scuttle-mcp
# A release holds the archives of its targets and nothing else.
for extra in scuttle-mcp-v1.2.3-x86_64-unknown-linux-gnu.tar.gz stray.tar.gz notes.txt .hidden; do
  rm -rf "$work/extra"
  cp -R "$work/good" "$work/extra"
  echo extra >"$work/extra/$extra"
  rejects "assemble: extra $extra" "unexpected file: $extra" \
    assemble.sh "$work/extra" 1.2.3 vitalis/scuttle-mcp
done
# shellcheck disable=SC2016 # The argument is meant to stay unexpanded.
rejects "assemble: bad repository" "bad repository" assemble.sh "$work/good" 1.2.3 'a/b$(id)'
zeros=$(printf '%064d' 0)
# bad_sums LABEL TEXT LINE...: render-installer.sh refuses a list of those archives.
bad_sums() {
  bad_label=$1 bad_text=$2
  shift 2
  printf '%s\n' "$@" >"$work/bad-sums"
  rejects "$bad_label" "$bad_text" \
    render-installer.sh "$work/bad-sums" 1.2.3 vitalis/scuttle-mcp "$work/rendered"
}
bad_sums "render: bad target" "unexpected file" "$zeros  scuttle-mcp-v1.2.3-x;id.tar.gz"
bad_sums "render: unknown target" "unexpected file" "$zeros  $archive" \
  "$zeros  scuttle-mcp-v1.2.3-x86_64-unknown-linux-gnu.tar.gz"
bad_sums "render: a target twice" "listed twice" "$zeros  $archive" "$zeros  $archive"
bad_sums "render: bad hash" "bad hash" "abc  $archive"
bad_sums "render: extra field" "bad hash" "$zeros  $archive extra"
: >"$work/bad-sums"
rejects "render: no archive" "missing file: $archive" \
  render-installer.sh "$work/bad-sums" 1.2.3 vitalis/scuttle-mcp "$work/rendered"

printf '%s cases, %s failed\n' "$cases" "$failures"
[ "$failures" -eq 0 ]
