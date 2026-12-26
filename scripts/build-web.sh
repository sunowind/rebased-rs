#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../web"
if [[ -e dist || -L dist ]]; then
  unsafe=$(find dist \( -type l -o -iname .git -o ! \( -type f -o -type d \) \) -print)
  if [[ ! -d dist || -n "$unsafe" ]]; then
    echo 'Refusing to replace unsafe web/dist (Git metadata, links or special files)' >&2
    exit 1
  fi
fi
if (( $# )); then
  exec vite build "$@"
fi

# Cargo tracks the embedded files. Preserve their mtimes only when the entire
# Vite output matches, including added and removed assets.
stage=$(mktemp -d .vite-build.XXXXXXXX)
trap 'rm -r -- "$stage"' EXIT
vite build --outDir "$stage/dist"
if [[ -d dist ]]; then
  if diff -qr "$stage/dist" dist >/dev/null; then
    echo 'Web assets unchanged'
    exit 0
  elif [[ $? != 1 ]]; then
    exit 1
  fi
  mv dist "$stage/previous"
fi
if ! mv "$stage/dist" dist; then
  if [[ -d "$stage/previous" ]]; then mv "$stage/previous" dist; fi
  exit 1
fi
