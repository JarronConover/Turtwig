#!/usr/bin/env bash
# Type-check the Mac app and its daemon from Linux (the box): cargo check for aarch64-apple-darwin.
#   check-mac.sh [--none | --all] [CARGO ARGS]
# With the extensions this box's layers need, like the a.box you run; --none: only rust/extensions.toml; --all: every one in rust/ext.
#
# Three build steps only run on a Mac, and a type check needs nothing they make: C and Objective-C code is "compiled" by a
# stand-in that writes empty files, speech to text's cmake build is skipped, and gpui's Metal shaders are an empty file. All of it
# stays in a target folder of its own, and the stand-ins are set for this one cargo only, so no real build can pick them up.
set -u
cd "$(dirname "$0")"
with=(../bin/ext cargo)
case "${1:-}" in
  --none) with=(env ABOX_LAYERS= ../bin/ext cargo) && shift ;;
  --all) with+=(--all) && shift ;;
esac
export PATH="$HOME/.cargo/bin:$PATH"
check=("${with[@]}" check -q -p agent-box-app -p agent-boxd --target aarch64-apple-darwin)
if [ "$(uname -s)" = Darwin ]; then exec "${check[@]}" "$@"; fi

CARGO_TARGET_DIR="${CARGO_TARGET_DIR:+$CARGO_TARGET_DIR/}target-mac"
mkdir -p "$CARGO_TARGET_DIR/stand-ins"
CARGO_TARGET_DIR=$(cd "$CARGO_TARGET_DIR" && pwd)
export CARGO_TARGET_DIR
cc=$CARGO_TARGET_DIR/stand-ins/cc ar=$CARGO_TARGET_DIR/stand-ins/ar
cat > "$cc" << 'SH'
#!/bin/sh
while [ $# -gt 0 ]; do [ "$1" = -o ] && { : > "$2"; exit; }; shift; done
SH
cat > "$ar" << 'SH'
#!/bin/sh
for a in "$@"; do case "$a" in *.a) : > "$a"; exit ;; esac; done
SH
chmod +x "$cc" "$ar"
# DOCS_RS: whisper-rs-sys takes its ready-made bindings and builds nothing.
check=(env DOCS_RS=1 "CC_aarch64_apple_darwin=$cc" "CXX_aarch64_apple_darwin=$cc" "AR_aarch64_apple_darwin=$ar" "${check[@]}")
rustup target add aarch64-apple-darwin > /dev/null 2>&1
shaders() { # whether one was missing
  local d made=1
  for d in "$CARGO_TARGET_DIR"/aarch64-apple-darwin/debug/build/gpui-pre-apple-*/out; do
    if [ -d "$d" ] && [ ! -e "$d/stitched_shaders.metal" ]; then touch "$d/stitched_shaders.metal" && made=0; fi
  done
  return $made
}
shaders
"${check[@]}" "$@" 2> "$CARGO_TARGET_DIR/first.log"
code=$?
if [ $code != 0 ] && shaders; then # the first check of this folder: it made the folder the shaders go in
  exec "${check[@]}" "$@"
fi
cat "$CARGO_TARGET_DIR/first.log" >&2
exit $code
