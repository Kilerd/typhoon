#!/usr/bin/env bash
#
# Builds the website, which is static files only: copies examples/ into
# web/examples/ together with the index the page fetches, and writes
# content-hashed copies of the stylesheet and the script under web/assets/
# alongside web/index.html, which links to them.
#
# Runs from any working directory and needs nothing but the usual command-line
# tools of Linux or macOS. Preview the result with:
#
#     web/build.sh && python3 -m http.server -d web 8000
#     # then open http://localhost:8000/

set -euo pipefail
# The same files in the same order on every machine: byte order, which is also
# the order of `/api/examples` (site/examples.ty).
export LC_ALL=C

web_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root_dir="$(cd "$web_dir/.." && pwd)"

# Left by builds from before the site was static only.
rm -rf "$web_dir/pkg"

# ---------------------------------------------------------------- examples
#
# On a host without `/api/examples`, such as GitHub Pages, the page fetches
# web/examples/index.json; every entry is one examples/*.ty file with the
# milestone it declares (DESIGN 7.1) and its first comment line as a
# description. site/examples.ty makes the same of the same files.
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
# Emit content-hashed copies of the browser assets into web/assets/ and render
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
main_out="$(emit_hashed "$web_dir/main.js" main js)"

cp "$web_dir/index.template.html" "$stage_dir/index.html"
replace_literal "$stage_dir/index.html" 'href="./style.css"' "href=\"./assets/$style_out\""
replace_literal "$stage_dir/index.html" 'src="./main.js"' "src=\"./assets/$main_out\""
mv "$stage_dir/index.html" "$web_dir/index.html"

echo
echo "built:"
for artifact in "$web_dir/assets/$style_out" "$web_dir/assets/$main_out"; do
  printf '    %-32s %s\n' "web/assets/$(basename "$artifact")" "$(du -h "$artifact" | cut -f1)"
done
echo "    web/index.html + $(grep -c '"file"' "$index") examples in web/examples/"
echo
echo "preview with: python3 -m http.server -d web 8000"
