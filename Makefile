.PHONY: check fmt lint test integration run worker register env up down

check: fmt lint test ## Run everything CI runs

fmt:
	cargo fmt --all -- --check

lint:
	cargo clippy --all-targets --locked -- -D warnings

test:
	cargo test --locked

run: ## Run the API on :8080
	set -a && . ./.env && set +a && cargo run -p docflow-api

worker: ## Run the worker on :9080 (needs a model server, see the README)
	set -a && . ./.env && set +a && cargo run -p docflow-worker

register: ## Register the running worker with Restate
	curl -fsS --retry 10 --retry-connrefused --retry-delay 1 \
		-X POST localhost:9070/deployments -H 'content-type: application/json' \
		-d '{"uri": "http://host.docker.internal:9080", "force": true}'

env: ## Create .env with generated local passwords
	./scripts/make-env.sh

up: ## Start Postgres, MinIO and Restate, and create the bucket
	docker compose up -d --wait
	set -a && . ./.env && set +a && cargo run -q -p docflow-store --example create_bucket

integration: ## Run the Postgres, MinIO and Restate tests (needs `make up` and .env)
	set -a && . ./.env && set +a && WORKER_HOST=host.docker.internal cargo test --locked -- --ignored

down:
	docker compose down
