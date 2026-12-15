# The typhoon website: site/server.ty compiled to a native binary by the
# compiler in this repository, serving the playground that web/build.sh builds.
# From the repository root:
#
#     docker build --build-arg GIT_SHA="$(git rev-parse HEAD)" -t typhoon-site .
#     docker run --rm -p 8080:8080 typhoon-site
#
# The final image is distroless (glibc only, no shell) and runs as the
# unprivileged user nonroot (uid 65532). It holds the server binary, the one
# shared library the binary needs beyond glibc (libgcc_s; Boehm GC is linked
# statically), the built playground under /srv/web and the example sources
# under /srv/examples. The server reads them into memory at start-up and never
# writes, so a read-only root file system with no writable mount is enough. It
# listens on $PORT when that is set (as Dokku does), else on 8080.
#
# Only the paths the build needs are copied in; .dockerignore keeps the rest of
# the checkout out of the build context.

# Pinned by digest, so that a commit always builds on the same base images; the
# tag in front says which ones they were.
ARG RUST_IMAGE=rust:1.100-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2
ARG RUNTIME_IMAGE=gcr.io/distroless/base-nossl-debian13:nonroot@sha256:a6d287ece9070d33e24682f426e24c95f3ee30ca5a5ffc0826d6be87aba0441b

# ------------------------------------------------------------------ toolchain
#
# clang links the programs the compiler emits (DESIGN 6.2), libgc-dev provides
# the static libgc.a it links them with, and the playground is WebAssembly.
FROM ${RUST_IMAGE} AS toolchain
RUN apt-get update \
 && apt-get install -y --no-install-recommends clang llvm libgc-dev \
 && rm -rf /var/lib/apt/lists/*
RUN rustup target add wasm32-unknown-unknown
WORKDIR /src
ENV CARGO_TARGET_DIR=/src/target

# The wasm-bindgen CLI has to be the exact version of the wasm-bindgen crate in
# the lockfile (web/build.sh checks). Its own stage, so it builds in parallel
# with the compiler and stays cached while Cargo.lock does not change.
FROM toolchain AS wasm-bindgen
COPY Cargo.lock ./
RUN version="$(awk '/^name = "wasm-bindgen"$/ { found = 1; next } \
                    found && /^version = / { gsub(/[",]/, "", $3); print $3; exit }' Cargo.lock)" \
 && test -n "$version" \
 && CARGO_TARGET_DIR=/tmp/wasm-bindgen-target \
    cargo install wasm-bindgen-cli --version "$version" --locked --root /opt/wasm-bindgen \
 && rm -rf /tmp/wasm-bindgen-target

# ---------------------------------------------------------------------- build
#
# Ordered from what changes least to what changes most, so that an edit to the
# site or the frontend does not rebuild the compiler.
FROM toolchain AS build
COPY Cargo.toml Cargo.lock ./
COPY crates crates

# The compiler and the runtime archive it links into every program. A native
# build does not need the wasm runtime the driver can embed.
RUN TYPHOON_SKIP_WASM_RUNTIME=1 cargo build --release --locked -p typhoon -p typhoon-runtime

# The playground: web/pkg (the compiler and the runtime as WebAssembly) and
# web/examples. Only its output goes into the image, not web/build.sh itself.
COPY --from=wasm-bindgen /opt/wasm-bindgen/bin/wasm-bindgen /usr/local/bin/wasm-bindgen
COPY examples examples
COPY web web
RUN bash web/build.sh \
 && mkdir -p /out/srv/web /out/srv/examples \
 && cp -R web/index.html web/main.js web/compiler.js web/style.css web/worker.js \
          web/worker_stream.js web/pkg web/examples /out/srv/web/ \
 && cp examples/*.ty /out/srv/examples/

# What /api/version reports: the compiler's version and the commit being built
# (there is no .git in the build context, so the commit comes in as an argument).
COPY site site
ARG GIT_SHA=unknown
RUN case "$GIT_SHA" in *[!0-9A-Za-z._-]*|"") echo "invalid GIT_SHA: $GIT_SHA" >&2; exit 1 ;; esac \
 && version="$(target/release/typhoon --version | awk '{ print $2 }')" \
 && printf '%s\n' \
      '# Written by the Dockerfile.' \
      "pub const COMPILER_VERSION: str = \"$version\"" \
      "pub const GIT_SHA: str = \"$GIT_SHA\"" \
      > site/build_info.ty

# The server, stripped, and the shared libraries it needs that the runtime
# image lacks: everything but glibc, which is only libgcc_s.
RUN mkdir -p /out/rootfs/usr/local/bin \
 && target/release/typhoon build site/server.ty -o /out/rootfs/usr/local/bin/typhoon-site \
 && llvm-strip /out/rootfs/usr/local/bin/typhoon-site \
 && for lib in $(readelf -d /out/rootfs/usr/local/bin/typhoon-site | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p'); do \
      case "$lib" in \
        libc.so.6|libm.so.6|ld-linux-*.so.*) ;; \
        libgcc_s.so.1) cp --parents "$(realpath "$(gcc -print-file-name=libgcc_s.so.1)")" /out/rootfs/ ;; \
        *) echo "unexpected shared library: $lib" >&2; exit 1 ;; \
      esac; \
    done

# -------------------------------------------------------------------- runtime
FROM ${RUNTIME_IMAGE}
ARG GIT_SHA=unknown
LABEL org.opencontainers.image.source="https://github.com/Kilerd/typhoon" \
      org.opencontainers.image.description="The Typhoon playground, served by a server written in Typhoon" \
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
