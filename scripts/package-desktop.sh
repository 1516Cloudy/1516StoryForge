#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ "$(uname -s)" != "Darwin" ]]; then
  printf '%s\n' 'This script builds native macOS packages. On Windows use scripts/package-windows.ps1.' >&2
  exit 1
fi

python3 scripts/prepare-desktop.py
npm ci
npm run desktop:build -- --bundles app,dmg "$@" -- --locked

mkdir -p dist
bundle_dir="target/release/bundle"
app_bundle="$bundle_dir/macos/1516短剧工厂.app"
if [[ ! -d "$app_bundle" ]]; then
  printf '%s\n' 'Build finished without the expected 1516短剧工厂.app bundle.' >&2
  exit 1
fi
ditto -c -k --sequesterRsrc --keepParent "$app_bundle" dist/1516StoryForge-macOS.app.zip
shopt -s nullglob
disk_images=("$bundle_dir/dmg/"*.dmg)
if [[ ${#disk_images[@]} -eq 0 ]]; then
  printf '%s\n' 'Build finished without a DMG package.' >&2
  exit 1
fi
cp "${disk_images[@]}" dist/
(
  cd dist
  shasum -a 256 1516StoryForge-macOS.app.zip > 1516StoryForge-macOS.app.zip.sha256
  for disk_image in "${disk_images[@]}"; do
    package_name="${disk_image##*/}"
    shasum -a 256 "$package_name" > "$package_name.sha256"
  done
)
printf '%s\n' "macOS app: $app_bundle" 'Installers and application ZIP: dist/'
