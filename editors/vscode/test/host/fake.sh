#!/bin/sh
exec "${HOST_NODE:?}" "$(dirname "$0")/fake-server.mjs" "${HOST_DIR:?}"
