#!/bin/sh
set -e

bin="$1"
shift

if [ "$(basename "$bin")" = "studio" ]; then
  if codesign -dv "$bin" 2>&1 | grep -q '^Signature=adhoc'; then
    identity="$(security find-identity -v -p codesigning | sed -n 's/^ *[0-9]*) \([0-9A-F]\{40\}\) "Apple Development: .*/\1/p' | head -n 1)"
    if [ -n "$identity" ]; then
      bundle_id="$(plutil -extract CFBundleIdentifier raw "$(dirname "$bin")/Ciart Studio.app/Contents/Info.plist")"
      codesign --force --sign "$identity" --identifier "$bundle_id" "$bin"
    fi
  fi
  app="$(dirname "$bin")/Ciart Studio.app/Contents/MacOS/Ciart Studio"
  if [ -x "$app" ]; then
    exec "$app" "$@"
  fi
fi

exec "$bin" "$@"
