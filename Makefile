.PHONY: check fmt lint test integration run env up down

check: fmt lint test ## Run everything CI runs

fmt:
	cargo fmt --all -- --check

lint:
	cargo clippy --all-targets --locked -- -D warnings

test:
	cargo test --locked

run:
	cargo run -p docflow-api

env: ## Create .env with generated local passwords
	./scripts/make-env.sh

up: ## Start Postgres and MinIO, and create the bucket
	docker compose up -d --wait
	set -a && . ./.env && set +a && cargo run -q -p docflow-store --example create_bucket

integration: ## Run the Postgres and MinIO tests (needs `make up` and .env)
	set -a && . ./.env && set +a && cargo test --locked -- --ignored

down:
	docker compose down
