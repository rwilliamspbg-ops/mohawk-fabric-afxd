# Mohawk Fabric AF_XDP plugin
#
# `make verify` runs formatting checks, clippy with warnings denied, and all
# tests. `make release` builds the optimized binary against the committed
# Cargo.lock; `make package` lists the .crate contents and `make
# package-artifact` builds/verifies the artifact itself.

CARGO ?= cargo

.PHONY: verify lint test fmt fmt-check clippy release check-locked package package-artifact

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

# Fail fast when Cargo.toml and Cargo.lock disagree.
check-locked:
	$(CARGO) metadata --locked --no-deps --format-version 1 >/dev/null

# Optimized binary; refuses to build if Cargo.lock is stale.
release: check-locked
	$(CARGO) build --release --locked

# List the files that would be included in the .crate artifact.
# Cargo refuses a dirty working tree, so commit changes before packaging.
package: check-locked
	$(CARGO) package --list

# Build and verify the .crate artifact in target/package/.
package-artifact: check-locked
	$(CARGO) package --locked
	@ls -l target/package/*.crate
