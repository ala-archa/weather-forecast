SPEC := doc/ala-archa-rust-spec-v1.0

LAB := cargo run --quiet --offline --locked -p lab --

.PHONY: check check-offline spec-check lab-prepare lab-test lab-up lab-status lab-down

check:
	rustc --version
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --locked -- -D warnings
	cargo test --workspace --locked

# Runs in a network namespace with nothing but loopback, so any network access fails.
check-offline:
	CARGO_NET_OFFLINE=true unshare -rn sh -c 'ip link set lo up && exec $(MAKE) check'

# Verifies the pristine spec bundle, build output stays outside of it.
spec-check:
	cd $(SPEC) && sha256sum -c SHA256SUMS --quiet
	CARGO_TARGET_DIR=$(CURDIR)/target/spec-lab sh $(SPEC)/lab/run.sh

# The only lab target that may use the network, to fetch crates.
lab-prepare:
	cd $(SPEC) && sha256sum -c SHA256SUMS --quiet
	cargo fetch --locked
	cargo build --workspace --offline --locked
	$(LAB) prepare config $(SPEC)

# Reads all fixtures without any network.
lab-test:
	$(LAB) fixtures config

lab-up:
	cargo build --workspace --offline --locked
	$(LAB) up config

lab-status:
	$(LAB) status config

lab-down:
	$(LAB) down config
