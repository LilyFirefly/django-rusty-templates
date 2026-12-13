set shell := ["bash", "-euox", "pipefail", "-c"]
set lazy

# Use the project's .venv when no virtual env is activated.
export VIRTUAL_ENV := env("VIRTUAL_ENV", justfile_directory() / ".venv")
export PATH := VIRTUAL_ENV / "bin" + ":" + env("PATH")

# pyo3 links the Rust tests against libpython without an rpath, so they need it on LD_LIBRARY_PATH.
python_libdir := `python3 -c 'import sysconfig; print(sysconfig.get_config_var("LIBDIR"))'`

# List available recipes
_default:
    @just --list --unsorted

# Bootstrap the environment for running the test suite
bootstrap:
    #!/usr/bin/env bash
    set -euox pipefail
    # Compile translations
    cd tests && django-admin compilemessages

# Run the checks CI runs on a pull request
pre-mr-check:
    just lint
    just rust-test
    just python-test

# Run clippy with the same flags as CI
[group('lint')]
lint:
    pre-commit run -a
    cargo clippy --locked --all-targets --all-features -- -D warnings

# Build the Rust extension and run the Python test suite (extra args forwarded to pytest)
[group('test')]
python-test *ARGS:
    maturin develop
    pytest {{ARGS}}

# Run the Rust test suite (extra args forwarded to cargo test)
[group('test')]
rust-test *ARGS:
    LD_LIBRARY_PATH="{{python_libdir}}" cargo test --workspace {{ARGS}}

# Run the Python test suite under coverage
[group('coverage')]
python-coverage:
    maturin develop
    pytest --cov

# Print a terminal Rust coverage report from the Python test suite
[group('coverage')]
rust-coverage:
    #!/usr/bin/env bash
    set -euox pipefail
    cargo llvm-cov clean --workspace
    source <(cargo llvm-cov show-env --sh)
    just rust-test
    maturin develop
    pytest
    cargo llvm-cov report --workspace

# Generate an HTML Rust coverage report and open it in the browser
[group('coverage')]
rust-coverage-browser:
    #!/usr/bin/env bash
    set -euox pipefail
    cargo llvm-cov clean --workspace
    source <(cargo llvm-cov show-env --sh)
    just rust-test
    maturin develop
    pytest
    cargo llvm-cov report --workspace --open
