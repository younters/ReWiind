# Build Linux packages from a Git snapshot. See docs/packaging.md.
FROM rust:1.100.1-slim AS builder
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    build-essential ca-certificates clang curl desktop-file-utils git lld llvm pkg-config python3 \
    fakeroot libarchive-tools makepkg pacman-package-manager rpm zstd \
    libsdl3-dev libgtk-3-dev liblzma-dev zlib1g-dev libharfbuzz-dev libfontconfig-dev libfreetype-dev \
    && mkdir -p /var/lib/pacman/local /var/lib/pacman/sync \
    && rm -rf /var/lib/apt/lists/*

# Debian's asm headers can be symlinks into /usr/lib/linux/uapi. Blood 0.0.20 checks
# the resolved paths against system include roots when compiling the UI dependency.
RUN mkdir -p /usr/local/include/asm && cp -L /usr/include/$(gcc -dumpmachine)/asm/*.h /usr/local/include/asm/

ARG TARGETARCH
RUN case "$TARGETARCH" in \
        arm64) arch=arm64; digest=0a743a752bc9577bb88f3b4a73ca159025f5397d893754c868adaec1799b280c ;; \
        amd64) arch=x86_64; digest=84c56ebaf9043debfb346ecb1e1463bfe58f95ad533884f2b26b890d7d7d91c7 ;; \
        *) exit 1 ;; \
    esac && curl -fLsS --retry 3 -o /tmp/blood.tar.gz \
    "https://github.com/anomalyco/blood/releases/download/v0.0.20/blood-0.0.20-linux-$arch.tar.gz" \
    && echo "$digest  /tmp/blood.tar.gz" | sha256sum -c - \
    && mkdir /opt/blood && tar -xzf /tmp/blood.tar.gz -C /opt/blood && rm /tmp/blood.tar.gz
ENV PATH="/opt/blood:${PATH}" BLOOD_CPU=generic
WORKDIR /work/rewiind
COPY . .
RUN ./scripts/build.sh
ARG VERSION
RUN desktop-file-validate scripts/linux/io.github.younters.ReWiind.desktop \
    && python3 scripts/package.py linux "$VERSION" \
    && python3 scripts/linux/installers.py target/packages/ReWiind-*-linux-*.tar.gz \
    && cd target/packages && sha256sum -c *.sha256

FROM scratch
COPY --from=builder /work/rewiind/target/packages/ /
