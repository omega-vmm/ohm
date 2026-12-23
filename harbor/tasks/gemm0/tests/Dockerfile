FROM ohm-harbor

COPY --from=ghcr.io/astral-sh/uv:0.12.5 /uv /usr/local/bin/
RUN UV_TOOL_DIR=/opt/uv UV_TOOL_BIN_DIR=/usr/local/bin \
    uv tool install harbor-rewardkit==0.2.4 --python /usr/bin/python3 --exclude-newer 2026-12-23

COPY . /tests/
