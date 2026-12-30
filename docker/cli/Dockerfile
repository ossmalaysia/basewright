FROM node:22-bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /opt/basewright
COPY package.json package-lock.json relay.js check.js ./
# The versions come from package-lock.json, and no package runs its own install
# script. Claude Code needs one step to put its program in place, so it is named here.
RUN npm ci --ignore-scripts && npm cache clean --force \
 && node node_modules/@anthropic-ai/claude-code/install.cjs \
 && ln -s /opt/basewright/node_modules/.bin/claude /opt/basewright/node_modules/.bin/codex /usr/local/bin/ \
 && claude --version && codex --version
WORKDIR /
# On Linux the server picks the user, so any user must be able to open this folder.
RUN useradd -m -u 10001 agent && chmod 755 /home/agent
USER agent
