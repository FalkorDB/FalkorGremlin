# Builds the module and an image that adds it to FalkorDB. From the repository root:
#   docker build -f packaging/Dockerfile -t falkorgremlin .
#   docker build -f packaging/Dockerfile --target module --output dist .
FROM rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS build
RUN apt-get update -qq && apt-get install -y -qq libclang-dev >/dev/null
WORKDIR /src
COPY . .
# The image already has the version from rust-toolchain.toml, without its lint and coverage tools.
RUN RUSTUP_TOOLCHAIN=1.100.1 cargo build --locked --release -p falkorgremlin-module

FROM scratch AS module
COPY --from=build /src/target/release/libfalkorgremlin_module.so /

FROM falkordb/falkordb:6.4.2@sha256:3a6c93812690b582ce53557111b00511f678c7a00537c2b3743d11635b1e86e6
COPY LICENSE /usr/share/doc/falkorgremlin/LICENSE
COPY --chmod=755 packaging/run-gremlin.sh /usr/local/bin/run-gremlin.sh
COPY --from=module --chmod=755 /libfalkorgremlin_module.so /usr/local/lib/libfalkorgremlin_module.so
ENV GREMLIN_GRAPH= GREMLIN_ARGS=
EXPOSE 8182
ENTRYPOINT ["/usr/local/bin/run-gremlin.sh"]
