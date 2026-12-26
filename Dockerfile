# Small, without a shell and without root rights. `make-image.sh` puts the two programs into
# `image/`, built for Linux.
FROM gcr.io/distroless/cc-debian13:nonroot
COPY image/limentin /limentin
COPY image/limentin-kubernetes /limentin-kubernetes
USER 65532:65532
ENTRYPOINT ["/limentin-kubernetes"]
