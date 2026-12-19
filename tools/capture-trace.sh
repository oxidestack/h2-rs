#!/usr/bin/env bash
# Captures the SQL Keycloak 26.5.3 sends to its dev-file H2 database: start-dev with H2's file trace at level 3
# (DEBUG: every statement with its parameters), a representative admin/token workload, a clean stop.
# Output: tests/fixtures/oracle-trace/{keycloakdb.trace.db.gz,keycloakdb.mv.db,workload.log}
set -euo pipefail

IMAGE=${IMAGE:-quay.io/keycloak/keycloak:26.5.3}
NAME=${NAME:-h2rs-trace-$$}
OUT=${OUT:-tests/fixtures/oracle-trace}
mkdir -p "$OUT"
LOG="$OUT/workload.log"
: > "$LOG"

# A workload file may define `setup` (start a sidecar, fill RUN_ARGS with extra `docker run` arguments for Keycloak and
# START_ARGS with extra `start-dev` arguments) and `teardown` (remove the sidecar); both run around the Keycloak
# container. A workload may also stop the container itself and run further `kc.sh` processes on its data.
RUN_ARGS=()
START_ARGS=()
if [ -n "${WORKLOAD:-}" ]; then
  # shellcheck source=/dev/null
  . "$(dirname "$0")/workloads/$WORKLOAD.sh"
fi
cleanup() {
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  if declare -F teardown >/dev/null; then teardown || true; fi
}
trap cleanup EXIT
if declare -F setup >/dev/null; then setup; fi

# dev-file appends db-url-properties verbatim: ...keycloakdb;TRACE_LEVEL_FILE=3;NON_KEYWORDS=VALUE;...
docker run -d --name "$NAME" ${RUN_ARGS[@]+"${RUN_ARGS[@]}"} -p 127.0.0.1::8080 -p 127.0.0.1::9000 \
  -e KC_BOOTSTRAP_ADMIN_USERNAME=admin -e KC_BOOTSTRAP_ADMIN_PASSWORD=admin -e KC_HEALTH_ENABLED=true \
  "$IMAGE" start-dev "--db-url-properties=;TRACE_LEVEL_FILE=3" ${START_ARGS[@]+"${START_ARGS[@]}"} >/dev/null
HTTP=$(docker port "$NAME" 8080/tcp | head -1 | sed 's/.*://')
MGMT=$(docker port "$NAME" 9000/tcp | head -1 | sed 's/.*://')
BASE="http://127.0.0.1:$HTTP"

for _ in $(seq 1 180); do
  curl -fsS "http://127.0.0.1:$MGMT/health/ready" >/dev/null 2>&1 && break
  sleep 1
done
curl -fsS "http://127.0.0.1:$MGMT/health/ready" >/dev/null

step() { echo "== $*" >> "$LOG"; }
call() { # call <method> <path> [curl args...]: prints status to the log, body to stdout
  local m=$1 p=$2; shift 2
  local body status
  body=$(curl -sS -X "$m" -w '\n%{http_code}' "$BASE$p" "$@")
  status=${body##*$'\n'}
  body=${body%$'\n'*}
  echo "$m $p -> $status" >> "$LOG"
  printf '%s' "$body"
}
json() { sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p"; }

step "admin token (password grant, admin-cli)"
TOKEN=$(call POST /realms/master/protocol/openid-connect/token \
  -d grant_type=password -d client_id=admin-cli -d username=admin -d password=admin | json access_token)
AUTH=(-H "Authorization: Bearer $TOKEN")
JS=(-H 'Content-Type: application/json')

step "admin reads"
call GET /admin/realms "${AUTH[@]}" >/dev/null
call GET /admin/realms/master "${AUTH[@]}" >/dev/null
call GET /admin/realms/master/clients "${AUTH[@]}" >/dev/null
call GET /admin/realms/master/users "${AUTH[@]}" >/dev/null
call GET /admin/realms/master/roles "${AUTH[@]}" >/dev/null
call GET /admin/serverinfo "${AUTH[@]}" >/dev/null

default_workload() {
  step "realm, client, roles, group, user"
  call POST /admin/realms "${AUTH[@]}" "${JS[@]}" -d '{"realm":"trace","enabled":true}' >/dev/null
  call POST /admin/realms/trace/clients "${AUTH[@]}" "${JS[@]}" \
    -d '{"clientId":"app","secret":"app-secret","publicClient":false,"serviceAccountsEnabled":true,"directAccessGrantsEnabled":true,"redirectUris":["http://localhost/*"]}' >/dev/null
  call POST /admin/realms/trace/roles "${AUTH[@]}" "${JS[@]}" -d '{"name":"reader"}' >/dev/null
  call POST /admin/realms/trace/groups "${AUTH[@]}" "${JS[@]}" -d '{"name":"staff"}' >/dev/null
  call POST /admin/realms/trace/users "${AUTH[@]}" "${JS[@]}" \
    -d '{"username":"alice","enabled":true,"email":"alice@example.org","firstName":"Alice","lastName":"Liddell","emailVerified":true,"credentials":[{"type":"password","value":"alice","temporary":false}],"attributes":{"dept":["eng"]}}' >/dev/null
  USER_ID=$(call GET '/admin/realms/trace/users?username=alice&exact=true' "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  GROUP_ID=$(call GET /admin/realms/trace/groups "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  ROLE=$(call GET /admin/realms/trace/roles/reader "${AUTH[@]}")
  call POST "/admin/realms/trace/users/$USER_ID/role-mappings/realm" "${AUTH[@]}" "${JS[@]}" -d "[$ROLE]" >/dev/null
  call PUT "/admin/realms/trace/users/$USER_ID/groups/$GROUP_ID" "${AUTH[@]}" >/dev/null
  call PUT "/admin/realms/trace/users/$USER_ID" "${AUTH[@]}" "${JS[@]}" -d '{"firstName":"Alicia"}' >/dev/null
  call GET "/admin/realms/trace/users/$USER_ID" "${AUTH[@]}" >/dev/null
  call GET '/admin/realms/trace/users?search=ali' "${AUTH[@]}" >/dev/null
  call GET /admin/realms/trace/users/count "${AUTH[@]}" >/dev/null

  step "tokens in the new realm"
  T=$(call POST /realms/trace/protocol/openid-connect/token \
    -d grant_type=password -d client_id=app -d client_secret=app-secret -d username=alice -d password=alice -d scope=openid)
  ACCESS=$(printf '%s' "$T" | json access_token)
  REFRESH=$(printf '%s' "$T" | json refresh_token)
  call POST /realms/trace/protocol/openid-connect/token -d grant_type=password -d client_id=app \
    -d client_secret=app-secret -d username=alice -d password=wrong >/dev/null
  call GET /realms/trace/protocol/openid-connect/userinfo -H "Authorization: Bearer $ACCESS" >/dev/null
  call POST /realms/trace/protocol/openid-connect/token/introspect -d client_id=app -d client_secret=app-secret \
    -d "token=$ACCESS" >/dev/null
  T2=$(call POST /realms/trace/protocol/openid-connect/token -d grant_type=refresh_token -d client_id=app \
    -d client_secret=app-secret -d "refresh_token=$REFRESH")
  REFRESH2=$(printf '%s' "$T2" | json refresh_token)
  call POST /realms/trace/protocol/openid-connect/token -d grant_type=client_credentials -d client_id=app \
    -d client_secret=app-secret >/dev/null
  call POST /realms/trace/protocol/openid-connect/logout -d client_id=app -d client_secret=app-secret \
    -d "refresh_token=$REFRESH2" >/dev/null
  call GET /realms/trace/.well-known/openid-configuration >/dev/null
  call GET /realms/trace/protocol/openid-connect/certs >/dev/null

  step "deletes"
  call DELETE "/admin/realms/trace/users/$USER_ID/groups/$GROUP_ID" "${AUTH[@]}" >/dev/null
  call DELETE "/admin/realms/trace/users/$USER_ID" "${AUTH[@]}" >/dev/null
  call DELETE /admin/realms/trace "${AUTH[@]}" >/dev/null

}

# WORKLOAD=<name> runs tools/workloads/<name>.sh (defining `workload`, with step/call/json, $AUTH and $JS) instead
# of the default one; OUT then names the corpus directory (tests/fixtures/oracle-trace-<name>).
if [ -n "${WORKLOAD:-}" ]; then
  workload
else
  default_workload
fi

step "clean stop"
docker stop -t 60 "$NAME" >/dev/null
docker cp "$NAME:/opt/keycloak/data/h2/keycloakdb.trace.db" "$OUT/keycloakdb.trace.db"
docker cp "$NAME:/opt/keycloak/data/h2/keycloakdb.mv.db" "$OUT/keycloakdb.mv.db"
gzip -9nf "$OUT/keycloakdb.trace.db"
echo "captured into $OUT" >&2
