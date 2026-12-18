FROM rust:1.92-bookworm AS rust-build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY config ./config
RUN cargo build --locked --release

FROM debian:bookworm-slim AS whisper-build
ARG WHISPER_VERSION=v1.9.5
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git cmake g++ make && rm -rf /var/lib/apt/lists/*
RUN git clone --depth 1 --branch "$WHISPER_VERSION" https://github.com/ggml-org/whisper.cpp.git /whisper
RUN cmake -S /whisper -B /whisper/build -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF -DWHISPER_BUILD_TESTS=OFF && cmake --build /whisper/build --target whisper-cli -j 2

FROM debian:bookworm-slim
ARG TARGETARCH
ARG NBOCR_VERSION=v0.2.3
ARG CHROMIUM_CACHE_BUST=2026-12
RUN echo "${CHROMIUM_CACHE_BUST}" > /dev/null && apt-get update && apt-get install -y --no-install-recommends ca-certificates tzdata locales chromium chromium-l10n chromium-sandbox ffmpeg xvfb x11vnc fonts-noto-cjk curl xz-utils && ln -snf /usr/share/zoneinfo/Asia/Shanghai /etc/localtime && echo Asia/Shanghai > /etc/timezone && sed -i 's/^# *zh_CN.UTF-8/zh_CN.UTF-8/' /etc/locale.gen && locale-gen zh_CN.UTF-8 && rm -rf /var/lib/apt/lists/*
RUN set -eux; \
    case "${TARGETARCH:-amd64}" in \
      amd64) NBOCR_TARGET="x86_64-unknown-linux-gnu"; NBOCR_SHA256="5e34f9c4d076e2e7034f655836e1031ec99abe287ffd0d375fda35cdec10eabc" ;; \
      arm64) NBOCR_TARGET="aarch64-unknown-linux-gnu"; NBOCR_SHA256="555145384af2c004fdc2bde25226ccc60b03669e2f3f6b222605dfa882b2d7ea" ;; \
      *) echo "unsupported arch: ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    curl -fsSL "https://github.com/zibo-chen/newbee-ocr-cli/releases/download/${NBOCR_VERSION}/newbee_ocr_cli-${NBOCR_TARGET}.tar.xz" -o /tmp/nbocr.tar.xz; \
    echo "${NBOCR_SHA256}  /tmp/nbocr.tar.xz" | sha256sum -c -; \
    mkdir -p /tmp/nbocr; \
    tar -xJf /tmp/nbocr.tar.xz -C /tmp/nbocr; \
    NBOCR_BIN="$(find /tmp/nbocr -type f -name nbocr | head -n 1)"; \
    test -n "$NBOCR_BIN"; \
    install -m 0755 "$NBOCR_BIN" /usr/local/bin/nbocr; \
    rm -rf /tmp/nbocr /tmp/nbocr.tar.xz
RUN mkdir -p /usr/share/novnc && curl -fsSL https://github.com/novnc/noVNC/archive/refs/tags/v1.6.0.tar.gz | tar -xz -C /usr/share/novnc --strip-components=1 && rm -rf /usr/share/novnc/utils /usr/share/novnc/tests /usr/share/novnc/.github

COPY --from=rust-build /build/target/release/shared-video-transcriber /usr/local/bin/shared-video-transcriber
COPY --from=whisper-build /whisper/build/bin/whisper-cli /usr/local/bin/whisper-cli
RUN useradd -m -u 1000 transcriber && mkdir -p /data /models && chown transcriber:transcriber /data /models
USER transcriber
WORKDIR /home/transcriber
ENV TZ=Asia/Shanghai LANG=zh_CN.UTF-8 LANGUAGE=zh_CN:zh LC_ALL=zh_CN.UTF-8 VIDEO_DATA_DIR=/data WHISPER_MODEL=/models/ggml-small.bin
EXPOSE 6080
ENTRYPOINT ["shared-video-transcriber"]
CMD ["--help"]
