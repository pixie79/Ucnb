# syntax=docker/dockerfile:1
# ucnb as a container for scheduled jobs: the same image runs as a job on any
# container platform (give the job as the command) or as an AWS Lambda
# function (the default command serves Lambda's invocations). arm64 only,
# which is the cheaper processor type to run.
#
# Build from a folder that holds the arm64 Linux release binary as `ucnb`:
#   docker build --platform linux/arm64 -f docker/Dockerfile -t ucnb <folder>
#
# The image holds ucnb, uv, and a ready Python environment for Python cells
# (pyarrow only). Your jobs repository builds its own image on top: FROM this
# one, COPY in the config, notebooks and SQL, and if the config names more
# Python packages, RUN ["ucnb", "python-env"] to install them at build time.

# Pinned; raise it on purpose, not by rebuilding.
ARG UV_VERSION=0.10.8
FROM ghcr.io/astral-sh/uv:${UV_VERSION} AS uv

# Python and its environment are made here, where there is a shell and a network,
# at the paths they will have in the final image.
FROM debian:bookworm-slim AS python
COPY --from=uv /uv /usr/local/bin/uv
COPY ucnb /usr/local/bin/ucnb
ENV UV_PYTHON_INSTALL_DIR=/opt/ucnb/uv-python \
    UV_PYTHON_PREFERENCE=only-managed \
    UV_LINK_MODE=copy \
    UV_CACHE_DIR=/tmp/uv-cache \
    UCNB_PYTHON_ENV=/opt/ucnb/python \
    XDG_CACHE_HOME=/tmp/ucnb-cache
RUN uv python install 3.12 && ucnb python-env && rm -rf /tmp/uv-cache /tmp/ucnb-cache

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=uv /uv /usr/local/bin/uv
COPY ucnb /usr/local/bin/ucnb
# Owned by the image's user, so an image built on this one can add packages.
COPY --from=python --chown=65532:65532 /opt/ucnb /opt/ucnb
# /tmp is the one place every platform lets a job write (Lambda's file system is
# otherwise read-only); the Python environment is ready-made and lives outside it.
ENV PATH=/usr/local/bin:/usr/bin:/bin \
    XDG_CACHE_HOME=/tmp/ucnb-cache \
    UV_CACHE_DIR=/tmp/uv-cache \
    UV_PYTHON_INSTALL_DIR=/opt/ucnb/uv-python \
    UV_PYTHON_PREFERENCE=only-managed \
    UV_LINK_MODE=copy \
    UCNB_PYTHON_ENV=/opt/ucnb/python
ENTRYPOINT ["/usr/local/bin/ucnb"]
CMD ["lambda"]
