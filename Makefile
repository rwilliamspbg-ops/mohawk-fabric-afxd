# Mohawk Fabric AF_XDP plugin
# `make verify` runs lint and all tests; `make lint` runs formatting and clippy.

CARGO ?= cargo

.PHONY: verify lint test fmt-check clippy fmt

verify: lint test

lint: fmt-check clippy

fmt-check:
	$(CARGO) fmt --all --check

clippy:
	$(CARGO) clippy --all-targets --all-features -- -D warnings

test:
	$(CARGO) test --all-targets --all-features

fmt:
	$(CARGO) fmt --all