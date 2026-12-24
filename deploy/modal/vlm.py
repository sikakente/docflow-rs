"""Serve docflow's vision model with vLLM on Modal, for running evals.

    modal deploy deploy/modal/vlm.py

See README.md in this folder for the whole run, including the access token.
"""

import json
import subprocess

import modal

MODEL = "Qwen/Qwen2.5-VL-7B-Instruct"
# Pinned, so a score can be traced to the exact weights that produced it.
REVISION = "cc594898137f460bfe9f0759e9844b3ce807cfb5"
PORT = 8000
MINUTES = 60

image = (
    modal.Image.from_registry("nvidia/cuda:12.9.0-devel-ubuntu22.04", add_python="3.12")
    .entrypoint([])
    # The pair Modal's own vLLM example pins.
    .uv_pip_install("vllm==0.21.0", "transformers==5.8.1")
    .env({"HF_XET_HIGH_PERFORMANCE": "1"})
)

app = modal.App("docflow-vlm")


@app.server(
    image=image,
    # 24 GB, the cheapest Modal GPU that holds the 7B weights (about 17 GB).
    gpu="L4",
    port=PORT,
    # Weights and compiled kernels are kept, so only the first start is slow.
    volumes={
        "/root/.cache/huggingface": modal.Volume.from_name(
            "docflow-huggingface-cache", create_if_missing=True
        ),
        "/root/.cache/vllm": modal.Volume.from_name("docflow-vllm-cache", create_if_missing=True),
    },
    # The first start downloads the weights.
    startup_timeout=30 * MINUTES,
    # Cost controls: never more than one GPU, and none after five idle minutes.
    max_containers=1,
    scaledown_window=5 * MINUTES,
    routing_region="eu-west",
    # The default, spelled out: requests without a Modal proxy token get a 401.
    unauthenticated=False,
)
class Vlm:
    @modal.enter()
    def start(self):
        self.process = subprocess.Popen(
            [
                "vllm",
                "serve",
                MODEL,
                "--revision",
                REVISION,
                "--served-model-name",
                MODEL,
                "--host",
                "0.0.0.0",
                "--port",
                str(PORT),
                "--max-model-len",
                "16384",
                # One page per request, scaled down to at most 2,560 image
                # tokens (28x28 pixels each) so large photos fit in 24 GB.
                "--limit-mm-per-prompt",
                json.dumps({"image": 1, "video": 0}),
                "--mm-processor-kwargs",
                json.dumps({"max_pixels": 2560 * 28 * 28}),
                # Ignore the model's own sampling defaults. Its repetition
                # penalty would discourage the repeated keys JSON needs.
                "--generation-config",
                "vllm",
            ]
        )

    @modal.exit()
    def stop(self):
        self.process.terminate()
