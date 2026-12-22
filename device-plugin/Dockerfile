# ohm-device-plugin: static, on nothing else.
FROM docker.io/library/golang:1.27 AS build
WORKDIR /src
COPY go.mod go.sum ./
RUN --mount=type=cache,target=/root/go/pkg/mod go mod download
COPY *.go ./
RUN --mount=type=cache,target=/root/go/pkg/mod --mount=type=cache,target=/root/.cache/go-build \
    CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o /ohm-device-plugin .

FROM scratch
COPY --from=build /ohm-device-plugin /ohm-device-plugin
ENTRYPOINT ["/ohm-device-plugin"]
