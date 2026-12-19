# The H2 jar the interop tests drive is the one Keycloak 26.5.3 ships (the oracle), not Maven Central's (their SHA-1s
# differ: Maven Central's is 13d72595…). It is committed as tools/h2-2.3.230.jar so CI, which cannot start containers,
# has it; `make h2-jar` re-extracts it from the image and `make check-jar` verifies it against tools/h2-2.3.230.jar.sha1.
IMAGE ?= quay.io/keycloak/keycloak:26.5.3
JAR := tools/h2-2.3.230.jar

.PHONY: h2-jar check-jar test deny
h2-jar:
	cid=$$(docker create $(IMAGE)) && \
	docker cp $$cid:/opt/keycloak/lib/lib/main/com.h2database.h2-2.3.230.jar $(JAR); \
	status=$$?; docker rm $$cid >/dev/null; [ $$status -eq 0 ] && $(MAKE) check-jar

check-jar:
	if command -v sha1sum >/dev/null; then sha1sum -c $(JAR).sha1; else shasum -a 1 -c $(JAR).sha1; fi

# The gate, as CI's `test` job runs it: `cargo test`, then how much of H2's own suites passes (tools/upstream-tallies,
# read from cargo's output, from the coverage tests/h2_scripts.rs copies to $H2RS_SCRIPTS_TALLY and from the per-class
# lines tests/h2_junit.rs writes to $H2RS_JUNIT_TALLY). The files sit in
# target/tally/ whatever cargo's target or build dir is. The exit code is cargo's, unless the tallies find
# tests/upstream-methods.txt stale.
TALLY := target/tally
test: check-jar
	mkdir -p $(TALLY) && rm -f $(TALLY)/*
	{ H2RS_SCRIPTS_TALLY=$(CURDIR)/$(TALLY)/h2-scripts-coverage.txt H2RS_JUNIT_TALLY=$(CURDIR)/$(TALLY)/h2-junit.txt \
	  cargo test --locked --no-fail-fast; \
	  echo $$? > $(TALLY)/cargo-test.exit; } 2>&1 | tee $(TALLY)/cargo-test.log
	sh tools/upstream-tallies $(TALLY)/cargo-test.log $(TALLY)/h2-scripts-coverage.txt tests/upstream-methods.txt \
	  $(TALLY)/h2-junit.txt
	exit "$$(cat $(TALLY)/cargo-test.exit)"

# The licence gate, as CI's `licenses` job runs it: every crate allowlisted or a named
# exception in deny.toml.
deny:
	cargo deny --locked check licenses

PY ?= python3
HOOKS_DIR ?= $(shell git rev-parse --git-path hooks)

.PHONY: public-check tools-test hooks
public-check: ## fail on a private name, a local path, an internal host or a worklog reference; PUSH=<remote> checks git's pre-push ref lines on stdin
	$(if $(PUBLIC_DENYLIST),PUBLIC_DENYLIST='$(PUBLIC_DENYLIST)') $(PY) tools/public/public_check.py $(if $(PUSH),--pre-push $(PUSH))

tools-test: ## the gate's own tests
	$(PY) -m unittest discover -s tools/public

hooks: ## install the pre-push hook: make public-check before every push
	@mkdir -p '$(HOOKS_DIR)'
	@if [ -e '$(HOOKS_DIR)/pre-push' ] && ! cmp -s tools/public/pre-push '$(HOOKS_DIR)/pre-push'; then \
		echo "hooks: $(HOOKS_DIR)/pre-push exists and differs from tools/public/pre-push; move it away first" >&2; exit 1; fi
	install -m 755 tools/public/pre-push '$(HOOKS_DIR)/pre-push'
