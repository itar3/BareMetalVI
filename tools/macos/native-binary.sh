# Shared by native-setup.sh and run-native.sh, from the workspace root.

# Puts rustup on PATH when it is installed but not on PATH yet. That happens
# right after the rustup.rs installer (until a new terminal opens) and with
# Homebrew's rustup formula, which is keg-only. Sets rustup_found to the
# folder it added, or leaves it empty when rustup was already on PATH.
# Returns 1 when there is no rustup.
find_rustup() {
  rustup_found=""
  command -v rustup >/dev/null 2>&1 && return 0
  local dir
  for dir in "${CARGO_HOME:-$HOME/.cargo}/bin" "${HOMEBREW_PREFIX:-/opt/homebrew}/opt/rustup/bin"; do
    if [[ -x "$dir/rustup" ]]; then
      export PATH="$dir:$PATH"
      rustup_found="$dir"
      return 0
    fi
  done
  return 1
}

# The console model run-native.sh reports when --console is not given, from the
# Mac's RAM in whole GiB. Series X declares 13.5 GiB of title memory: more than
# Metal's working set on 16 GB Macs (#8), and it can still run out of GPU
# memory at the world load on 24 GB (#79, #110). Series S declares 7.6 GiB.
default_console() {
  if (( $1 <= 24 )); then echo series-s; else echo series-x; fi
}

# Cargo resolves environment overrides and local/global build.target-dir config.
# plutil is part of macOS and decodes JSON strings without losing path quoting.
native_binary() {
  local target_dir
  if ! command -v cargo >/dev/null 2>&1 && ! find_rustup; then
    echo "Cargo is not on your PATH. Install rustup from https://rustup.rs, then run tools/macos/native-setup.sh." >&2
    return 1
  fi
  if ! target_dir=$(set -o pipefail
    cargo metadata --format-version 1 --no-deps --offline |
      /usr/bin/plutil -extract target_directory raw -expect string -o - -
  ); then
    echo "Cannot resolve Cargo's target directory. Check the Cargo error above and your Cargo configuration/toolchain." >&2
    return 1
  fi
  if [[ -z "$target_dir" || "$target_dir" != /* ]]; then
    echo "Cargo metadata did not provide an absolute target directory." >&2
    return 1
  fi
  printf '%s/x86_64-apple-darwin/release/baremetal\n' "$target_dir"
}

launcher_settings_dir() {
  printf '%s/Library/Application Support/BareMetalVI\n' "$HOME"
}

valid_app_name() {
  local LC_ALL=C
  [[ -n "$1" && ${#1} -le 120 && "$1" != .* && "$1" != */* && "$1" != *:* &&
     "$1" != *[[:cntrl:]]* && "$1" != [[:space:]]* && "$1" != *[[:space:]] ]]
}

launcher_app_name() {
  local name file
  file="$(launcher_settings_dir)/AppName"
  if [[ -f "$file" ]] && name=$(cat "$file") && valid_app_name "$name"; then
    printf '%s\n' "$name"
  else
    printf '%s\n' baremetal
  fi
}

remember_game_path() {
  local directory pending
  directory=$(launcher_settings_dir) || return 1
  mkdir -p "$directory" || return 1
  pending=$(mktemp "$directory/.game-path.XXXXXX") || return 1
  if printf '%s' "$1" > "$pending" && mv -f "$pending" "$directory/GamePath"; then
    return 0
  fi
  rm -f "$pending"
  return 1
}

is_app_icon() {
  [[ -f "$1" && $(/usr/bin/sips -g format "$1" 2>/dev/null | tail -n 1) == "  format: icns" ]]
}

# Called under the bundle lock. A legacy or scripted icon is shaped once per
# input fingerprint. The original file stays at its existing path.
launcher_resolve_icon() (
  local source="$1" bin="$2"
  if [[ $(/usr/bin/xattr -p org.baremetalvi.rounded-icon "$source" 2>/dev/null) == 1 ]]; then
    printf '%s\n' "$source"
    return 0
  fi
  local cache="${bin}.rounded-icon.icns" stamp="${bin}.rounded-icon.sha256"
  local fingerprint scratch root
  fingerprint=$(/usr/bin/shasum -a 256 "$source" | /usr/bin/awk '{print $1}') || return 1
  if [[ ! -f "$cache" || ! -f "$stamp" || $(cat "$stamp") != "$fingerprint" ]]; then
    root=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd) || return 1
    scratch=$(mktemp -d "$(dirname "$bin")/.rounded-icon.XXXXXX") || return 1
    trap 'rm -rf "$scratch"' EXIT
    /bin/bash "$root/launcher-settings.sh" --convert-icon "$source" "$scratch/rounded.icns" &&
      mv -f "$scratch/rounded.icns" "$cache" &&
      printf '%s\n' "$fingerprint" > "$stamp" || return 1
  fi
  printf '%s\n' "$cache"
)

# Serialize writes to a bundle across setup, launches, and the Settings panel.
stage_native_bundle() {
  local script="${BASH_SOURCE[0]}"
  /usr/bin/lockf -k "$(dirname "$1")/.baremetal-bundle.lock" /bin/bash -c '
    source "$1"
    stage_native_bundle_locked "$2"
  ' bash "$script" "$1"
}

# Wraps the built host executable in a minimal .app bundle beside it so macOS
# sees an Info.plist with LSApplicationCategoryType=public.app-category.games
# and LSSupportsGameMode=true, allowing Game Mode to engage in full screen (#29).
# Prints the bundled executable path.
stage_native_bundle_locked() {
  local bin="$1"
  local name="${2-$(launcher_app_name)}"
  valid_app_name "$name" || return 1
  local bundle="$(dirname "$bin")/$name.app"
  local contents="$bundle/Contents"
  local macos="$contents/MacOS"
  local app_bin="$macos/baremetal"
  local plist="$contents/Info.plist"
  local icon="$contents/Resources/AppIcon.icns"
  local source_icon="${BAREMETAL_APP_ICON-$(launcher_settings_dir)/AppIcon.icns}"
  local stamp="${bundle}.sha256"
  local src_hash
  src_hash=$(/usr/bin/shasum -a 256 "$bin" | /usr/bin/awk '{print $1}') || return 1
  local changed=0
  if [[ -L "$bundle" ]] || { [[ "$name" != baremetal && -e "$bundle" ]] &&
      [[ $(/usr/bin/plutil -extract CFBundleIdentifier raw -o - "$plist" 2>/dev/null) != dev.baremetal.native ]]; }; then
    echo "An unrelated item already uses this app name: $bundle" >&2
    return 1
  fi
  mkdir -p "$macos" || return 1
  cat > "$plist.tmp" <<'PLIST' || return 1
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>baremetal</string>
  <key>CFBundleExecutable</key>
  <string>baremetal</string>
  <key>CFBundleIdentifier</key>
  <string>dev.baremetal.native</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>baremetal</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.games</string>
  <key>LSSupportsGameMode</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST
  if [[ "$name" != baremetal ]]; then
    /usr/bin/plutil -replace CFBundleDisplayName -string "$name" "$plist.tmp" || return 1
    if (( ${#name} <= 15 )); then
      /usr/bin/plutil -replace CFBundleName -string "$name" "$plist.tmp" || return 1
    fi
  fi
  if [[ -n "$source_icon" && ! -f "$source_icon" ]]; then
    [[ -z "${BAREMETAL_APP_ICON+x}" ]] || echo "App icon not found: $source_icon" >&2
    source_icon=""
  fi
  if [[ -n "$source_icon" ]]; then
    if ! source_icon=$(launcher_resolve_icon "$source_icon" "$bin"); then
      echo "Could not prepare the rounded app icon." >&2
      source_icon=""
    fi
  fi
  if [[ -n "$source_icon" ]] && ! cmp -s "$source_icon" "$icon"; then
    rm -f "$stamp" || return 1
    if is_app_icon "$source_icon" &&
      mkdir -p "$(dirname "$icon")" && cp -X "$source_icon" "$icon.tmp" && mv -f "$icon.tmp" "$icon"; then
      changed=1
    else
      echo "Could not stage app icon: $source_icon" >&2
      rm -f "$icon.tmp"
      source_icon=""
    fi
  fi
  if [[ -n "$source_icon" ]]; then
    /usr/bin/plutil -insert CFBundleIconFile -string AppIcon.icns "$plist.tmp" || return 1
  elif [[ -e "$icon" ]]; then
    rm -f "$stamp" || return 1
    rm -f "$icon" || return 1
    changed=1
  fi
  if [[ ! -f "$plist" ]] || ! cmp -s "$plist.tmp" "$plist"; then
    rm -f "$stamp" || return 1
    mv -f "$plist.tmp" "$plist" || return 1
    changed=1
  else
    rm -f "$plist.tmp"
  fi
  # Track the source binary with a SHA-256 stamp rather than `cmp -s "$bin" "$app_bin"`,
  # because `codesign --force` rewrites Mach-O signatures inside `$app_bin`.
  if [[ ! -x "$app_bin" || ! -f "$stamp" || "$(cat "$stamp" 2>/dev/null)" != "$src_hash" ]]; then
    changed=1
  fi
  if (( changed )); then
    # codesign rewrites the executable. Replace the vnode first so Settings
    # can restage a bundle without rewriting a running process's executable.
    local next_bin
    next_bin=$(mktemp "$(dirname "$bin")/.baremetal-executable.XXXXXX") || return 1
    if ! cp "$bin" "$next_bin" || ! chmod +x "$next_bin" || ! mv -f "$next_bin" "$app_bin"; then
      rm -f "$next_bin"
      return 1
    fi
    rm -f "$contents/.source-sha256"
    local sign_ok=1
    if [[ -x /usr/bin/codesign ]]; then
      /usr/bin/codesign --force --sign - "$bundle" >/dev/null 2>&1 || sign_ok=0
    fi
    if (( sign_ok )); then
      printf '%s\n' "$src_hash" > "$stamp" || return 1
    else
      rm -f "$stamp"
      if [[ -n "$source_icon" ]]; then
        echo "Could not sign the bundle with its custom icon. Retrying with the default icon." >&2
        BAREMETAL_APP_ICON= stage_native_bundle_locked "$bin" "$name"
        return $?
      fi
    fi
    touch "$bundle" || return 1
  fi
  printf '%s\n' "$app_bin"
}
