SPEC := doc/ala-archa-rust-spec-v1.0

.PHONY: check check-offline spec-check

check:
	rustc --version
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --locked -- -D warnings
	cargo test --workspace --locked

# Runs in an empty network namespace, so any network access fails.
check-offline:
	CARGO_NET_OFFLINE=true unshare -rn $(MAKE) check

# Verifies the pristine spec bundle, build output stays outside of it.
spec-check:
	cd $(SPEC) && sha256sum -c SHA256SUMS --quiet
	CARGO_TARGET_DIR=$(CURDIR)/target/spec-lab sh $(SPEC)/lab/run.sh
