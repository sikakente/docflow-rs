# Score a real model on Modal

Serves `Qwen/Qwen2.5-VL-7B-Instruct` with vLLM on one L4 GPU, for as long as an eval takes. It is for evals, not production.

**Cost.** The L4 was about $0.74 an hour in December 2026, plus CPU and memory. Modal's Starter plan includes $30 of credit a month ([pricing](https://modal.com/pricing)). The GPU stops five minutes after the last request, and there is never more than one.

**Access.** The endpoint is on the internet, but Modal refuses any request without a proxy token. docflow sends the token as `VLM_API_KEY`. Never commit it.

## 1. Deploy

From the repo root, with a [Modal](https://modal.com) account:

```sh
python3 -m venv .venv && . .venv/bin/activate
pip install modal==1.7.1
modal setup                          # signs in through the browser
modal deploy deploy/modal/vlm.py     # prints the URL
modal workspace proxy-tokens create --name docflow-evals
```

The last command shows the token's id (`wk-…`) and secret (`ws-…`) once.

## 2. Point docflow at it

```sh
export VLM_BASE_URL=https://YOUR-URL.modal.direct/v1
export VLM_MODEL=Qwen/Qwen2.5-VL-7B-Instruct
export VLM_API_KEY=wk-YOUR-ID.ws-YOUR-SECRET     # id, a dot, then the secret
export VLM_TIMEOUT_SECS=300
```

Wait for the model. While the GPU is off, Modal answers 503 instead of queueing, and the first request starts it. The first start also downloads about 17 GB.

```sh
until curl -fsS -H "Authorization: Bearer $VLM_API_KEY" "$VLM_BASE_URL/models"; do sleep 10; done
```

A 401 here means the token is wrong. If it is still 503 after half an hour, stop and read `modal app logs docflow-vlm`.

## 3. Run the evals

Start with one page. It leaves the README alone:

```sh
cargo run -p docflow-eval -- run --extractor vlm --limit 1
```

Then 20 CORD receipts, which fills in the README's results table:

```sh
pip install datasets pillow
python3 scripts/fetch-cord.py test
make eval-model EVAL_ARGS="--format cord --data data/cord/test --limit 20"
```

If the GPU stopped while you were reading the first result, run the wait loop again. Otherwise every page fails with a 503.

What the numbers mean: [docs/evals.md](../../docs/evals.md).

## 4. Shut it down

```sh
modal app stop docflow-vlm
modal volume delete docflow-huggingface-cache    # optional: the saved weights
modal volume delete docflow-vllm-cache
```

Delete the token too, with `modal workspace proxy-tokens list` and `delete`.
