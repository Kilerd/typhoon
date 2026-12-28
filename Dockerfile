# The typhoon website: site/server.ty compiled to a native binary by a released
# Typhoon compiler, serving the static files that web/build.sh writes. From the
# repository root:
#
#     docker build --build-arg GIT_SHA="$(git rev-parse HEAD)" -t typhoon-site .
#     docker run --rm -p 8080:8080 typhoon-site
#
# The compiler is the release that .github/bootstrap-seed.json pins by its
# SHA-256. Releases are pinned for Linux on x86-64 and on arm64, so this image
# builds natively on both `linux/amd64` and `linux/arm64`. Rust builds nothing
# but the runtime library that is linked into the server.
#
# The final image is distroless (glibc only, no shell) and runs as the
# unprivileged user nonroot (uid 65532). It holds the server binary, the one
# shared library the binary needs beyond glibc (libgcc_s; Boehm GC is linked
# statically), the built page under /srv/web and the example sources under
# /srv/examples. The server reads them into memory at start-up and never
# writes, so a read-only root file system with no writable mount is enough. It
# listens on $PORT when that is set (as Dokku does), else on 8080.
#
# Only the paths the build needs are copied in; .dockerignore keeps the rest of
# the checkout out of the build context.

# Pinned by digest, so that a commit always builds on the same base images; the
# tag in front says which ones they were. Both digests are OCI image indices
# that carry a linux/amd64 and a linux/arm64 submanifest, so Buildx picks the
# one for the current `--platform` without rewriting the pin.
ARG RUST_IMAGE=rust:1.100-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2
ARG RUNTIME_IMAGE=gcr.io/distroless/base-nossl-debian13:nonroot@sha256:a6d287ece9070d33e24682f426e24c95f3ee30ca5a5ffc0826d6be87aba0441b

# ------------------------------------------------------------------ toolchain
#
# clang links the programs the compiler emits (DESIGN 6.2), libgc-dev provides
# the static libgc.a it links them with, and python3 downloads the compiler.
FROM ${RUST_IMAGE} AS toolchain
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates clang libgc-dev llvm python3 \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
ENV CARGO_TARGET_DIR=/src/target

# ------------------------------------------------------------------- compiler
#
# Downloaded, checked and unpacked by the functions the bootstrap itself uses:
# HTTPS only, redirects included; nothing is read from the archive before its
# SHA-256 is the pinned one; and it may hold only regular files with plain names
# below its one directory. Its own stage, so it stays cached while neither file
# changes, and only the compiler goes on to the next one.
FROM toolchain AS compiler
COPY .github/bootstrap-seed.json .github/
COPY .github/scripts/bootstrap.py .github/scripts/
RUN python3 - <<'EOF'
import platform
import sys
from pathlib import Path

sys.path.insert(0, "/src/.github/scripts")
import bootstrap

try:
    target = bootstrap.host_target(platform.system(), platform.machine())
    seed = bootstrap.load_seed(bootstrap.SEED_MANIFEST, Path("/tmp/seed"), target)
    archive, _ = bootstrap.seed_archive(seed, bootstrap.https_opener(), bootstrap.Timeouts())
    compiler = bootstrap.seed_compiler(seed, archive)
except bootstrap.BootstrapError as err:
    sys.exit(f"error: {err}")
typhoon = Path("/usr/local/bin/typhoon")
typhoon.write_bytes(compiler)
typhoon.chmod(0o755)
print(f"installed {seed}")
EOF
RUN typhoon --version

# ---------------------------------------------------------------------- build
#
# Ordered from what changes least to what changes most, so that an edit to the
# site or the page does not rebuild the runtime.
FROM toolchain AS build
COPY Cargo.toml Cargo.lock ./
COPY crates crates

# The runtime archive the compiler links into every program.
RUN cargo build --release --locked -p typhoon-runtime
ENV TYPHOON_RUNTIME_LIB=/src/target/release/libtyphoon_runtime.a
COPY --from=compiler /usr/local/bin/typhoon /usr/local/bin/typhoon

# The page: web/index.html, content-hashed web/assets/ and web/examples/. The
# unhashed sources they are made from stay out of the image.
COPY examples examples
COPY web web
RUN bash web/build.sh \
 && mkdir -p /out/srv/web /out/srv/examples \
 && cp -R web/index.html web/assets web/examples /out/srv/web/ \
 && cp examples/*.ty /out/srv/examples/

# What /api/version reports: the compiler's version and the commit being built
# (there is no .git in the build context, so the commit comes in as an argument).
COPY site site
ARG GIT_SHA=unknown
RUN case "$GIT_SHA" in *[!0-9A-Za-z._-]*|"") echo "invalid GIT_SHA: $GIT_SHA" >&2; exit 1 ;; esac \
 && version="$(typhoon --version | awk '{ print $2 }')" \
 && test -n "$version" \
 && printf '%s\n' \
      '# Written by the Dockerfile.' \
      "pub const COMPILER_VERSION: str = \"$version\";" \
      "pub const GIT_SHA: str = \"$GIT_SHA\";" \
      > site/build_info.ty

# The server, stripped.
RUN mkdir -p /out/rootfs/usr/local/bin \
 && typhoon build site/server.ty -o /out/rootfs/usr/local/bin/typhoon-site \
 && llvm-strip /out/rootfs/usr/local/bin/typhoon-site

# The shared libraries it needs that the runtime image lacks: everything but
# glibc, which is only libgcc_s. Whatever cannot be read or is not expected here
# stops the build, as the server would only fail to start later.
RUN bash -euo pipefail <<'EOF'
dynamic="$(readelf -d /out/rootfs/usr/local/bin/typhoon-site)"
count=0
while IFS= read -r line; do
  [[ "$line" == *"(NEEDED)"* ]] || continue
  if ! [[ "$line" =~ \[([^][]+)\]$ ]]; then
    echo "error: no library name in this line of readelf: $line" >&2
    exit 1
  fi
  library="${BASH_REMATCH[1]}"
  count=$((count + 1))
  case "$library" in
    libc.so.6 | libm.so.6 | ld-linux-x86-64.so.2 | ld-linux-aarch64.so.1) ;;
    libgcc_s.so.1)
      # `gcc -print-file-name` gives the path for the current architecture, so
      # `cp --parents` preserves it: `/lib/x86_64-linux-gnu/` or
      # `/lib/aarch64-linux-gnu/` on Debian trixie.
      file="$(gcc -print-file-name=libgcc_s.so.1)"
      file="$(realpath -e "$file")"
      cp --parents "$file" /out/rootfs/
      ;;
    *)
      echo "error: unexpected shared library: $library" >&2
      exit 1
      ;;
  esac
done <<< "$dynamic"
if [ "$count" -eq 0 ]; then
  echo "error: readelf lists no shared library, not even libc" >&2
  exit 1
fi
EOF

# -------------------------------------------------------------------- runtime
FROM ${RUNTIME_IMAGE}
ARG GIT_SHA=unknown
LABEL org.opencontainers.image.source="https://github.com/Kilerd/typhoon" \
      org.opencontainers.image.description="The Typhoon website, served by a server written in Typhoon" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.revision="${GIT_SHA}"
COPY --from=build /out/rootfs/ /
COPY --from=build /out/srv /srv
WORKDIR /srv
# nonroot in the distroless image, numeric so that runtimes can check it.
USER 65532:65532
# The default port; a PORT environment variable overrides it.
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/typhoon-site"]
