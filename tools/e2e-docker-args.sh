#!/usr/bin/env bash
# Print the extra `docker run` arguments for one E2E script, for the generic
# `just e2e-func` / `just e2e-visual` recipes.
#
#   tools/e2e-docker-args.sh tests/e2e/visual/settings-trust.sh
#
# The arguments are whatever the calling recipe put in SCRIBE_E2E_DOCKER_ARGS
# (space-separated words): a capability, a read-only mount, or an `-e NAME=VALUE`
# that overrides one knob of the script's declared rig.
#
# A script whose rig needs docker-level arguments names them in a
# `# e2e-docker: <arguments>` header. The entrypoints cannot supply those from
# inside the container, and this helper does not take them from the header
# either: what a test container may mount or be granted stays in the justfile.
# So when the header names arguments the caller did not pass, this fails instead
# of letting the script run with the wrong rig.
set -euo pipefail

script_path=${1:?usage: e2e-docker-args.sh <path to the E2E script>}
supplied=" ${SCRIBE_E2E_DOCKER_ARGS:-} "

while IFS= read -r needed; do
    needed="${needed%"${needed##*[![:space:]]}"}"
    [ -n "$needed" ] || continue
    if [[ "$supplied" != *" $needed "* ]]; then
        {
            printf 'ERROR: %s declares `# e2e-docker: %s`.\n' "$script_path" "$needed"
            printf 'Only its own recipe passes that to docker; run that recipe instead of the\n'
            printf 'generic one (`just e2e-rig-check --list` prints each script with its recipe).\n'
        } >&2
        exit 2
    fi
done < <(sed -n 's/^# e2e-docker:[[:space:]]*//p' "$script_path" 2>/dev/null)

printf '%s\n' "${SCRIBE_E2E_DOCKER_ARGS:-}"
