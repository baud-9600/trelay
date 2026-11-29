UPSTREAM_TAG ?= 202611291
UPSTREAM_REPO ?= https://github.com/typerelay/typerelay.git

.PHONY: upstream build test clean

upstream:
	@test -d upstream/crates/client || \
		git clone --depth 1 --branch $(UPSTREAM_TAG) $(UPSTREAM_REPO) upstream

build: upstream
	cargo build --release --bin trelay

test: upstream
	cargo test --bin trelay

clean:
	cargo clean
