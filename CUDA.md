# NVIDIA CUDA support on Linux

Blue Onyx can use the ONNX Runtime CUDA execution provider on Linux. CUDA is a
separate build feature so the regular CPU image does not require NVIDIA
libraries.

## Container build (recommended)

Requirements:

- Linux x86_64 with a supported NVIDIA GPU and driver
- Docker Engine with the NVIDIA Container Toolkit configured

The supplied CUDA 12.8/cuDNN 9 image requires an NVIDIA R570-series driver
or newer and packages Microsoft's official prebuilt ONNX Runtime 1.32.0 CUDA 12
libraries for Linux x86_64. For older/custom GPU architectures or aarch64/Jetson
devices, use a native source build (see below).

Verify the container runtime first:

```bash
docker run --rm --gpus all nvidia/cuda:12.8.1-base-ubuntu24.04 nvidia-smi
```

Build and run Blue Onyx:

```bash
docker build -f Dockerfile.cuda -t blue-onyx-cuda:0.9.0 .
docker run --rm --gpus all -p 32168:32168 blue-onyx-cuda:0.9.0
```

Published releases are tagged as
`ghcr.io/xnorpx/blue_onyx:<version>-cuda` and
`ghcr.io/xnorpx/blue_onyx:latest-cuda`.

Or use the included Compose file:

```bash
mkdir -p config logs
sudo chown -R 10001:10001 config logs
docker compose -f deployment/docker-compose.cuda.yml up -d
```

Open `http://localhost:32168/stats` and confirm that **Execution Provider** is
`CUDA(GPU 0)`. Use `--gpu-index N` to select another GPU. Pass `--force-cpu` to
run the CUDA image on CPU.

CUDA provider registration is strict. When CUDA, cuDNN, the selected GPU, or an
ONNX Runtime provider library cannot be loaded, detector initialization fails
with the provider error instead of reporting GPU inference while silently using
the CPU.

The default image packages ONNX Runtime 1.32.0 (`gpu_cuda12`) with CUDA 12.8 and
cuDNN 9. Override `CUDA_VERSION`, `ONNXRUNTIME_VERSION`, or
`ONNXRUNTIME_CUDA_FLAVOR` (for example `gpu_cuda13` with a CUDA 13 runtime image)
with Docker build arguments when a different supported combination is required.

## Native build

Install a CUDA toolkit and cuDNN version supported by ONNX Runtime 1.32, then
set their roots if they are not in the default locations:

```bash
export CUDA_HOME=/usr/local/cuda
export CUDNN_HOME=/usr
# Include at least one architecture >= 75. ONNX Runtime 1.32 links its
# CUDA LLM support only when such an architecture is present.
export BLUE_ONYX_CUDA_ARCHITECTURES="61;75"
cargo build --release --features cuda
```

`BLUE_ONYX_CUDA_ARCHITECTURES` is optional. It accepts CMake's semicolon-separated
architecture list. A native CUDA build emits `libonnxruntime.so`,
`libonnxruntime_providers_shared.so`, and `libonnxruntime_providers_cuda.so`
beside the Blue Onyx binaries; keep these files together when deploying.

The `cuda` and `openvino` Cargo features represent alternative Linux GPU
images. If both are selected, CUDA takes precedence.
