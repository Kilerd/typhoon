#!/bin/sh
# The server that `typhoon.server.path` names in the tests. It notes its process number, and which of the servers
# before it are still alive, and then becomes the real one: `exec` keeps the number.
set -eu
: "${TYPHOON:?}" "${HOST_DIR:?}"
touch "$HOST_DIR/servers"
while read -r pid; do
  if kill -0 "$pid" 2>/dev/null; then echo "overlap $pid $$" >> "$HOST_DIR/overlaps"; fi
done < "$HOST_DIR/servers"
echo "$$" >> "$HOST_DIR/servers"
TYPHOON_LSP_LOG=debug exec "$TYPHOON" "$@" 2>> "$HOST_DIR/log"
