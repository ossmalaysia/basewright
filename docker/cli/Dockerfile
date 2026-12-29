FROM node:22-bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* \
 && npm install -g @anthropic-ai/claude-code @openai/codex && npm cache clean --force
COPY relay.js /opt/basewright/relay.js
RUN useradd -m -u 10001 agent
USER agent
