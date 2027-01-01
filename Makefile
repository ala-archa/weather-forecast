SPEC := doc/ala-archa-rust-spec-v1.0
ADDENDUM := doc/ala-archa-spec-v1.2-temperature-addendum
WINDOWS := doc/ala-archa-spec-v1.3.1-weather-windows

LAB := cargo run --quiet --offline --locked -p lab --

.PHONY: check check-offline check-page page-tests page-stand basemap geo-check spec-check plan-status lab-prepare lab-test lab-chaos lab-up lab-status lab-down

check:
	rustc --version
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --locked -- -D warnings
	cargo test --workspace --locked
	@# GDAL and GRIB belong to the server alone, the edge node has to build without them.
	tree=$$(cargo tree --locked -p edge --target all --prefix none) && ! echo "$$tree" | grep -E '^(gdal|grib)'

# Runs in a network namespace with nothing but loopback, so any network access fails.
check-offline:
	CARGO_NET_OFFLINE=true unshare -rn sh -c 'ip link set lo up && exec $(MAKE) check'

# Opens the page of the map in a real Chrome: make check-page CHROME=<path>. Needs Node.
# The build with the tab of departures goes first, the usual one stays in the target directory.
check-page:
	@command -v "$(CHROME)" >/dev/null || { echo 'set CHROME to the path of the browser' >&2; exit 1; }
	node --test crates/edge/web/test/*.test.js
	cargo clippy --offline --locked -p edge --all-targets --features departures -- -D warnings
	$(MAKE) page-tests FEATURES='--features departures'
	$(MAKE) page-stand
	$(MAKE) page-tests

page-tests:
	cargo test --offline --locked -p edge $(FEATURES) --test page --no-run
	CHROME="$(CHROME)" unshare -rn sh -c 'ip link set lo up && \
		exec cargo test --offline --locked -p edge $(FEATURES) --test page -- --include-ignored --nocapture'

# The phone at the whole stand: the link and the node of the hut go away and come back.
page-stand:
	cargo build --offline --locked -p valley -p edge --features edge/departures
	cargo test --offline --locked -p lab --test stand --no-run
	CHROME="$(CHROME)" unshare -rn sh -c 'ip link set lo up && \
		exec cargo test --offline --locked -p lab --test stand -- --ignored --nocapture phone'

# Makes the background of the map anew: make basemap OSM=<answer of Overpass>. Needs Python with
# GDAL and NumPy, see crates/edge/web/terrain/README.md.
basemap:
	@test -f "$(OSM)" || { echo 'set OSM to the saved answer of Overpass' >&2; exit 1; }
	python3 -B tools/basemap.py "$(OSM)" $(SPEC)/geo/data/cop_all.tif crates/edge/web/terrain

# Repeats the preparation of the reference rasters and of those of the product area. Needs Python with GDAL and NumPy.
geo-check:
	mkdir -p target/geo-check
	cd target/geo-check && PROJ_NETWORK=OFF python3 -B $(CURDIR)/$(SPEC)/geo/selftest_geo.py
	PROJ_NETWORK=OFF python3 -B tools/area.py --check

# Verifies both pristine spec bundles, build output stays outside of them.
spec-check:
	cd $(SPEC) && sha256sum -c SHA256SUMS --quiet
	CARGO_TARGET_DIR=$(CURDIR)/target/spec-lab sh $(SPEC)/lab/run.sh
	cd $(ADDENDUM) && sha256sum -c SHA256SUMS --quiet
	python3 -B $(ADDENDUM)/tools/check.py
	CARGO_TARGET_DIR=$(CURDIR)/target/spec-addendum cargo test --quiet --offline --locked \
		--manifest-path $(ADDENDUM)/rust-reference/Cargo.toml
	CARGO_TARGET_DIR=$(CURDIR)/target/spec-addendum cargo run --quiet --release --offline --locked \
		--manifest-path $(ADDENDUM)/rust-reference/Cargo.toml --example replay
	cd $(WINDOWS) && sha256sum -c SHA256SUMS --quiet
	python3 -B $(WINDOWS)/tools/check.py
	python3 -B $(WINDOWS)/tools/audit_evidence.py
	node $(WINDOWS)/client/test.mjs
	CARGO_TARGET_DIR=$(CURDIR)/target/spec-windows cargo test --quiet --offline --locked \
		--manifest-path $(WINDOWS)/kernel/Cargo.toml

# Shows which steps of PLAN.md and STEPS.md can be started.
plan-status:
	python3 -B $(ADDENDUM)/tools/status.py PLAN.md --steps STEPS.md --all
	@echo
	python3 -B $(WINDOWS)/tools/status.py PLAN.md STEPS.md --steps WINDOWS.md --all

# The only lab target that may use the network, to fetch crates.
lab-prepare:
	cd $(SPEC) && sha256sum -c SHA256SUMS --quiet
	cargo fetch --locked
	cargo build --workspace --offline --locked
	$(LAB) prepare config $(SPEC)

# Reads all fixtures without any network.
lab-test:
	$(LAB) fixtures config

# Scenarios A01-A16 and T01-T16 without any network, needs CHROME like check-page. The report is
# written after a failure too: target/checks/acceptance.xml for JUnit and acceptance.md.
lab-chaos:
	mkdir -p target/checks
	-$(MAKE) check-offline >target/checks/offline.log 2>&1
	-$(MAKE) check-page >target/checks/page.log 2>&1
	python3 -B tools/acceptance.py target/checks/offline.log target/checks/page.log

lab-up:
	cargo build --workspace --offline --locked
	$(LAB) up config

lab-status:
	$(LAB) status config

lab-down:
	$(LAB) down config
