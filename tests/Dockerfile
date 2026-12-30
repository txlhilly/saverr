# From the project root:
# docker build -f tests/Dockerfile -t saverr-tests .
# docker run --rm --network none saverr-tests
FROM rust:1-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends python3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home tester

# Run as an ordinary user so the filesystem permission tests are meaningful.
USER tester
WORKDIR /home/tester
ENV CARGO_HOME=/home/tester/.cargo CARGO_BUILD_JOBS=2 CARGO_PROFILE_RELEASE_LTO=false
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
COPY static/ static/
RUN cargo test --locked --release --no-run \
    && cargo build --locked --release --features dev-overrides
COPY tests/*.py tests/
CMD ["sh", "-ec", "cargo test --offline --locked --release && python3 tests/smoke_test.py target/release/saverr && python3 tests/security_test.py target/release/saverr"]
