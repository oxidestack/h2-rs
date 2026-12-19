# Workload "import-export": the process-level paths. `start-dev --import-realm` imports two realm files
# (tools/workloads/import-export/*.json, mounted in data/import) while Keycloak starts; some admin and token traffic
# follows; Keycloak is stopped and `kc.sh export` then runs three times against the same data/h2 (a named volume at
# data/, the same TRACE_LEVEL_FILE=3 settings, so one trace file records every process): all realms to a directory,
# all realms to a file, one realm to a directory with one file per user. Sourced by tools/capture-trace.sh.
IE_VOL=${IE_VOL:-h2rs-data-$$}

setup() {
  local dir
  dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/import-export
  docker volume create "$IE_VOL" >/dev/null
  RUN_ARGS=(-v "$IE_VOL:/opt/keycloak/data" -v "$dir/imp.json:/opt/keycloak/data/import/imp.json:ro"
    -v "$dir/imp2.json:/opt/keycloak/data/import/imp2.json:ro")
  START_ARGS=(--import-realm)
}

teardown() {
  docker volume rm -f "$IE_VOL" >/dev/null 2>&1 || true
}

# kc_export <label> <export args...>: one `kc.sh export` process on the stopped server's data volume.
kc_export() {
  local label=$1; shift
  step "kc.sh export $label"
  local out code
  out=$(docker run --rm --name "$NAME-export" -v "$IE_VOL:/opt/keycloak/data" "$IMAGE" export \
    "--db-url-properties=;TRACE_LEVEL_FILE=3" "$@" 2>&1) && code=0 || code=$?
  echo "kc.sh export $* -> exit $code" >> "$LOG"
  printf '%s\n' "$out" | grep -E 'Export finished|Exporting|ERROR' >> "$LOG" || true
  [ "$code" = 0 ]
}

workload() {
  step "the startup import happened"
  call GET /admin/realms "${AUTH[@]}" >/dev/null
  call GET /admin/realms/imp "${AUTH[@]}" >/dev/null
  call GET /admin/realms/imp2 "${AUTH[@]}" >/dev/null
  call GET /admin/realms/imp/clients "${AUTH[@]}" >/dev/null
  call GET /admin/realms/imp/users "${AUTH[@]}" >/dev/null
  call GET /admin/realms/imp/groups "${AUTH[@]}" >/dev/null
  call GET /admin/realms/imp/roles "${AUTH[@]}" >/dev/null
  call GET /admin/realms/imp/identity-provider/instances "${AUTH[@]}" >/dev/null
  call GET /admin/realms/imp/client-scopes "${AUTH[@]}" >/dev/null

  step "tokens for imported users and clients"
  local T ACCESS
  T=$(call POST /realms/imp/protocol/openid-connect/token -d grant_type=password -d client_id=portal \
    -d client_secret=portal-secret -d username=alice -d password=alice -d scope=openid)
  ACCESS=$(printf '%s' "$T" | json access_token)
  call GET /realms/imp/protocol/openid-connect/userinfo -H "Authorization: Bearer $ACCESS" >/dev/null
  call POST /realms/imp/protocol/openid-connect/token -d grant_type=client_credentials -d client_id=portal \
    -d client_secret=portal-secret >/dev/null
  call POST /realms/imp/protocol/openid-connect/token -d grant_type=password -d client_id=portal \
    -d client_secret=portal-secret -d username=bob -d password=bob >/dev/null
  call POST /realms/imp2/protocol/openid-connect/token -d grant_type=password -d client_id=cli \
    -d client_secret=cli-secret -d username=carol -d password=carol >/dev/null

  step "an organization and a client scope created through the API"
  call POST /admin/realms/imp/organizations "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"acme","alias":"acme","enabled":true,"description":"Acme","domains":[{"name":"acme.example","verified":false}]}' >/dev/null
  call POST /admin/realms/imp/client-scopes "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"profile-extra","protocol":"openid-connect","attributes":{"include.in.token.scope":"true"},"protocolMappers":[{"name":"dept","protocol":"openid-connect","protocolMapper":"oidc-usermodel-attribute-mapper","config":{"user.attribute":"dept","claim.name":"dept","jsonType.label":"String","id.token.claim":"true","access.token.claim":"true"}}]}' >/dev/null

  step "partial import into a running server, partial export"
  call POST /admin/realms/imp/partialImport "${AUTH[@]}" "${JS[@]}" \
    -d '{"ifResourceExists":"SKIP","roles":{"realm":[{"name":"auditor"}]},"groups":[{"name":"extra"}],"users":[{"username":"dave","enabled":true,"email":"dave@example.org","firstName":"Dave","lastName":"Grohl"}]}' >&2
  call POST "/admin/realms/imp/partial-export?exportClients=true&exportGroupsAndRoles=true" "${AUTH[@]}" >/dev/null

  step "stop Keycloak, export from the same database"
  docker stop -t 60 "$NAME" >/dev/null
  kc_export "all realms to a directory" --dir /opt/keycloak/data/export-dir
  kc_export "all realms to a file" --file /opt/keycloak/data/export.json
  kc_export "one realm, a file per user" --dir /opt/keycloak/data/export-imp --realm imp \
    --users different_files --users-per-file 1
}
