#!/usr/bin/env bash
#
# Builds the website and playground: compiles crates/playground to WebAssembly,
# runs wasm-bindgen over it into web/pkg, copies examples/ into web/examples
# together with the index the page fetches, and writes content-hashed browser
# assets under web/assets/ alongside web/index.html.
#
# It also assembles the half of the page that *runs* programs (DESIGN 6.2.1):
# the Typhoon runtime compiled to wasm, and the loader that wires it to the
# module the playground emits. Both land in web/pkg next to the frontend (used
# directly by Node.js checks) and as hashed copies in web/assets/ (served to
# browsers with immutable caching).
#
# Runs from any working directory. Preview the result with:
#
#     web/build.sh && python3 -m http.server -d web 8000
#     # then open http://localhost:8000/

set -euo pipefail

web_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root_dir="$(cd "$web_dir/.." && pwd)"
target="wasm32-unknown-unknown"
# A profile of our own: the workspace's [profile.release] carries debug info
# for the native compiler, which would triple the size of the .wasm.
profile="wasm-release"

# The wasm-bindgen CLI must be the exact version of the wasm-bindgen crate the
# module was built against, so take the version from the lockfile.
wb_version="$(
  awk '/^name = "wasm-bindgen"$/ { found = 1; next }
       found && /^version = / { gsub(/[",]/, "", $3); print $3; exit }' \
    "$root_dir/Cargo.lock"
)"
if [ -z "$wb_version" ]; then
  echo "error: could not find the wasm-bindgen version in Cargo.lock" >&2
  exit 1
fi

if ! command -v wasm-bindgen >/dev/null 2>&1; then
  echo "error: wasm-bindgen not found; install it with" >&2
  echo "    cargo install wasm-bindgen-cli --version $wb_version" >&2
  exit 1
fi

installed="$(wasm-bindgen --version | awk '{ print $2 }')"
if [ "$installed" != "$wb_version" ]; then
  echo "error: wasm-bindgen $installed does not match the crate ($wb_version); install it with" >&2
  echo "    cargo install wasm-bindgen-cli --version $wb_version --force" >&2
  exit 1
fi

if ! rustc --print target-list | grep -qx "$target"; then
  echo "error: this toolchain does not know the target $target" >&2
  exit 1
fi

echo "==> cargo build -p typhoon-playground --target $target --profile $profile"
cargo build \
  --manifest-path "$root_dir/Cargo.toml" \
  -p typhoon-playground \
  --target "$target" \
  --profile "$profile"

wasm_in="$root_dir/target/$target/$profile/typhoon_playground.wasm"
if [ ! -f "$wasm_in" ]; then
  echo "error: $wasm_in was not produced" >&2
  exit 1
fi

# `--experimental-reset-state-function` generates `__wbg_reset_state`, which
# web/compiler.js calls to replace the instance after a compilation traps, as
# one over the memory limit does (DESIGN 6.4).
echo "==> wasm-bindgen --target web --out-dir web/pkg"
rm -rf "$web_dir/pkg"
wasm-bindgen "$wasm_in" \
  --target web \
  --no-typescript \
  --experimental-reset-state-function \
  --out-dir "$web_dir/pkg"

# ----------------------------------------------------------------- runtime
#
# The second half of every Typhoon wasm program: the module that owns the
# linear memory and exports the `ty_*` ABI the compiled program imports. The
# runtime's manifest stays a `staticlib` for native builds, so the wasm build
# asks for the `cdylib` on the command line instead of adding a crate type that
# every native build would then have to link. This is exactly what
# crates/driver/build.rs does for the CLI.
echo "==> cargo rustc -p typhoon-runtime --target $target --profile $profile --crate-type cdylib"
cargo rustc \
  --manifest-path "$root_dir/Cargo.toml" \
  -p typhoon-runtime \
  --target "$target" \
  --profile "$profile" \
  --crate-type cdylib

runtime_in="$root_dir/target/$target/$profile/typhoon_runtime.wasm"
if [ ! -f "$runtime_in" ]; then
  echo "error: $runtime_in was not produced" >&2
  exit 1
fi
# Named after what the loader and the CLI call it, not after the crate.
cp "$runtime_in" "$web_dir/pkg/typhoon_rt.wasm"

# ------------------------------------------------------------------ loader
#
# A verbatim copy of the CLI's loader: crates/driver/assets/loader.js is the
# single source of truth (the CLI embeds the same bytes in the .js it writes),
# so web/pkg/loader.js must never be edited in place — every build overwrites
# it, and a fix belongs in crates/driver/assets/loader.js.
echo "==> copying the wasm loader"
cp "$root_dir/crates/driver/assets/loader.js" "$web_dir/pkg/loader.js"

# ---------------------------------------------------------------- examples
#
# The dropdown fetches web/examples/index.json; every entry is one
# examples/*.ty file with the milestone it declares (DESIGN 7.1) and its first
# comment line as a description.
echo "==> copying examples"
rm -rf "$web_dir/examples"
mkdir -p "$web_dir/examples"

index="$web_dir/examples/index.json"
printf '[\n' >"$index"
first=1
for source in "$root_dir/examples/"*.ty; do
  [ -e "$source" ] || continue
  file="$(basename "$source")"
  # The golden-test directives (`# expect:`, `# milestone:`, ...) mean nothing
  # in the browser and read like syntax, so the copy keeps only the prose.
  # `sed -E` for portability: BSD sed (macOS) has no \| alternation.
  sed -E '/^# *(milestone|expect|error|errors|exit|stderr|stderr-exact|arg|env|stdin|stdin-file|wasm):/d' "$source" \
    >"$web_dir/examples/$file"

  milestone="$(sed -n 's/^# milestone: *\([A-Za-z0-9]*\).*/\1/p' "$source" | head -n 1)"
  [ -n "$milestone" ] || milestone="?"
  # The first comment line that is prose rather than a test directive
  # describes what the example shows.
  description="$(
    awk '/^#/ {
           line = $0
           sub(/^# ?/, "", line)
           if (line !~ /^(milestone|expect|error|errors|exit|stderr|stderr-exact|arg|env|stdin|stdin-file|wasm):/ && line != "") {
             print line
             exit
           }
         }' "$source" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
  )"

  [ "$first" -eq 1 ] || printf ',\n' >>"$index"
  first=0
  printf '  { "name": "%s", "file": "%s", "milestone": "%s", "description": "%s" }' \
    "${file%.ty}" "$file" "$milestone" "$description" >>"$index"
done
printf '\n]\n' >>"$index"

# ------------------------------------------------------------------ assets
#
# Emit content-hashed copies of every browser asset into web/assets/ (bottom-up
# so each file's hash covers its final rewritten import paths) and render
# web/index.html from web/index.template.html. site/server.ty serves files
# under assets/ with `Cache-Control: public, max-age=31536000, immutable` while
# keeping index.html and examples/ on `no-cache`.

hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{ print substr($1, 1, 10) }'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{ print substr($1, 1, 10) }'
  else
    echo "error: need sha256sum or shasum to hash web assets" >&2
    exit 1
  fi
}

replace_literal() {
  local file="$1" needle="$2" repl="$3" tmp="${1}.tmp"
  if ! grep -Fq -- "$needle" "$file"; then
    echo "error: expected literal '$needle' in $file" >&2
    exit 1
  fi
  awk -v needle="$needle" -v repl="$repl" '
    {
      out = ""
      rest = $0
      while ((i = index(rest, needle)) > 0) {
        out = out substr(rest, 1, i - 1) repl
        rest = substr(rest, i + length(needle))
      }
      print out rest
    }
  ' "$file" >"$tmp"
  mv "$tmp" "$file"
}

emit_hashed() {
  local src="$1" stem="$2" ext="$3" hash out
  hash="$(hash_file "$src")"
  out="${stem}.${hash}.${ext}"
  cp "$src" "$web_dir/assets/$out"
  printf '%s' "$out"
}

echo "==> hashing browser assets into web/assets/"
rm -rf "$web_dir/assets"
mkdir -p "$web_dir/assets"
stage_dir="$(mktemp -d)"
trap 'rm -rf "$stage_dir"' EXIT

style_out="$(emit_hashed "$web_dir/style.css" style css)"
compiler_out="$(emit_hashed "$web_dir/compiler.js" compiler js)"
worker_stream_out="$(emit_hashed "$web_dir/worker_stream.js" worker_stream js)"
loader_out="$(emit_hashed "$web_dir/pkg/loader.js" loader js)"
rt_wasm_out="$(emit_hashed "$web_dir/pkg/typhoon_rt.wasm" typhoon_rt wasm)"
pg_wasm_out="$(emit_hashed "$web_dir/pkg/typhoon_playground_bg.wasm" typhoon_playground_bg wasm)"

cp "$web_dir/pkg/typhoon_playground.js" "$stage_dir/typhoon_playground.js"
replace_literal "$stage_dir/typhoon_playground.js" "typhoon_playground_bg.wasm" "$pg_wasm_out"
pg_js_out="$(emit_hashed "$stage_dir/typhoon_playground.js" typhoon_playground js)"

cp "$web_dir/worker.js" "$stage_dir/worker.js"
replace_literal "$stage_dir/worker.js" '"./pkg/loader.js"' "\"./$loader_out\""
replace_literal "$stage_dir/worker.js" '"./worker_stream.js"' "\"./$worker_stream_out\""
worker_out="$(emit_hashed "$stage_dir/worker.js" worker js)"

cp "$web_dir/main.js" "$stage_dir/main.js"
replace_literal "$stage_dir/main.js" '"./compiler.js"' "\"./$compiler_out\""
replace_literal "$stage_dir/main.js" '"./pkg/typhoon_rt.wasm"' "\"./$rt_wasm_out\""
replace_literal "$stage_dir/main.js" '"./worker.js"' "\"./$worker_out\""
replace_literal "$stage_dir/main.js" '"./pkg/typhoon_playground.js"' "\"./$pg_js_out\""
main_out="$(emit_hashed "$stage_dir/main.js" main js)"

cp "$web_dir/index.template.html" "$stage_dir/index.html"
replace_literal "$stage_dir/index.html" 'href="./style.css"' "href=\"./assets/$style_out\""
replace_literal "$stage_dir/index.html" 'src="./main.js"' "src=\"./assets/$main_out\""
mv "$stage_dir/index.html" "$web_dir/index.html"

echo
echo "built:"
for artifact in \
  "$web_dir/assets/$style_out" \
  "$web_dir/assets/$main_out" \
  "$web_dir/assets/$compiler_out" \
  "$web_dir/assets/$worker_out" \
  "$web_dir/assets/$worker_stream_out" \
  "$web_dir/assets/$loader_out" \
  "$web_dir/assets/$pg_js_out" \
  "$web_dir/assets/$pg_wasm_out" \
  "$web_dir/assets/$rt_wasm_out"; do
  printf '    %-44s %s\n' "web/assets/$(basename "$artifact")" "$(du -h "$artifact" | cut -f1)"
done
echo "    web/index.html + $(grep -c '"file"' "$index") examples in web/examples/"
echo
echo "preview with: python3 -m http.server -d web 8000"
