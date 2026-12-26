# ucnb as a container for scheduled jobs on AWS: the same image runs as a
# Fargate task (give the job as the command) or as a Lambda function (the
# default command serves Lambda's invocations). arm64 only, which is the
# cheaper of AWS's two processor types.
#
# Build from a folder that holds the arm64 Linux release binary as `ucnb`:
#   docker build --platform linux/arm64 -f docker/Dockerfile -t ucnb <folder>
#
# The image holds ucnb and nothing else. Your jobs repository builds its own
# image on top: FROM this one, then COPY in the config, notebooks and SQL.
FROM gcr.io/distroless/cc-debian12:nonroot
COPY ucnb /usr/local/bin/ucnb
# Lambda's file system is read-only apart from /tmp.
ENV XDG_CACHE_HOME=/tmp/ucnb-cache
ENTRYPOINT ["/usr/local/bin/ucnb"]
CMD ["lambda"]
