.PHONY: check fmt lint test run env up down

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

up:
	docker compose up -d --wait

down:
	docker compose down
