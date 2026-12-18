IMAGE_NAME     := price-aggregator
CONTAINER_NAME := price-aggregator

.PHONY: build run dev release test lint fmt check

build:
	docker build -t $(IMAGE_NAME) .

run:
	-docker rm -f $(CONTAINER_NAME) 2>/dev/null
	docker run -d -t -p 8000:8000 --name $(CONTAINER_NAME) --restart unless-stopped $(IMAGE_NAME)
	docker logs -f $(CONTAINER_NAME)

dev:
	cargo run

release:
	@test -n "$(VERSION)" || { echo "usage: make release VERSION=x.y.z"; exit 1; }
	git tag "v$(VERSION)" && git push origin "v$(VERSION)"

test:
	cargo test

lint:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings

fmt:
	cargo fmt

check: lint test
