FROM debian:trixie-slim

LABEL maintainer="xnorpx@outlook.com"
LABEL description="Blue Onyx docker container"

ENV LD_LIBRARY_PATH=/app:${LD_LIBRARY_PATH}
ENV ORT_DYLIB_PATH=/app/libonnxruntime.so

# Install dependencies
RUN apt-get update && \
    apt-get install -y --no-install-recommends ca-certificates openssl && \
    rm -rf /var/lib/apt/lists/* && \
    useradd --create-home --no-log-init blueonyx && \
    mkdir -p /app && \
    chown blueonyx:blueonyx /app

# Set working directory
WORKDIR /app

# Copy application files and set ownership
COPY --chown=blueonyx:blueonyx blue_onyx libonnxruntime.so ./

# Switch to non-root user
USER blueonyx

# Expose port
EXPOSE 32168

# Define entrypoint
ENTRYPOINT ["./blue_onyx"]
