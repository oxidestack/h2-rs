# Workload "groups": a group tree, members, group role mappings and attributes, admin and user events (enabled with
# details), login failures, offline tokens, sessions, and a partial realm export. Sourced by tools/capture-trace.sh.
workload() {
  local ID
  step "realm with events enabled"
  call POST /admin/realms "${AUTH[@]}" "${JS[@]}" -d '{"realm":"grp","enabled":true,"eventsEnabled":true,"eventsExpiration":3600,"adminEventsEnabled":true,"adminEventsDetailsEnabled":true,"enabledEventTypes":["LOGIN","LOGIN_ERROR","LOGOUT","REFRESH_TOKEN","CODE_TO_TOKEN"]}' >/dev/null
  call POST /admin/realms/grp/clients "${AUTH[@]}" "${JS[@]}" \
    -d '{"clientId":"app","secret":"app-secret","publicClient":false,"directAccessGrantsEnabled":true,"redirectUris":["http://localhost/*"]}' >/dev/null
  call POST /admin/realms/grp/roles "${AUTH[@]}" "${JS[@]}" -d '{"name":"reader"}' >/dev/null
  call POST /admin/realms/grp/roles "${AUTH[@]}" "${JS[@]}" -d '{"name":"writer"}' >/dev/null

  step "group tree"
  call POST /admin/realms/grp/groups "${AUTH[@]}" "${JS[@]}" -d '{"name":"company","attributes":{"kind":["root"]}}' >/dev/null
  call POST /admin/realms/grp/groups "${AUTH[@]}" "${JS[@]}" -d '{"name":"partners"}' >/dev/null
  local ROOT PARTNERS
  ROOT=$(call GET '/admin/realms/grp/groups?search=company&exact=true' "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  PARTNERS=$(call GET '/admin/realms/grp/groups?search=partners&exact=true' "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call POST "/admin/realms/grp/groups/$ROOT/children" "${AUTH[@]}" "${JS[@]}" -d '{"name":"eng","attributes":{"kind":["team"],"cost":["a","b"]}}' >/dev/null
  call POST "/admin/realms/grp/groups/$ROOT/children" "${AUTH[@]}" "${JS[@]}" -d '{"name":"ops"}' >/dev/null
  local ENG
  ENG=$(call GET "/admin/realms/grp/groups/$ROOT/children" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)","name":"eng".*/\1/p')
  call POST "/admin/realms/grp/groups/$ENG/children" "${AUTH[@]}" "${JS[@]}" -d '{"name":"backend"}' >/dev/null
  call PUT "/admin/realms/grp/groups/$ENG" "${AUTH[@]}" "${JS[@]}" -d '{"name":"eng","attributes":{"kind":["team"],"cost":["c"]}}' >/dev/null
  call GET /admin/realms/grp/groups "${AUTH[@]}" >/dev/null
  call GET '/admin/realms/grp/groups?briefRepresentation=false&first=0&max=10' "${AUTH[@]}" >/dev/null
  call GET '/admin/realms/grp/groups?search=back' "${AUTH[@]}" >/dev/null
  call GET '/admin/realms/grp/groups?q=kind:team&populateHierarchy=true' "${AUTH[@]}" >/dev/null
  call GET /admin/realms/grp/groups/count "${AUTH[@]}" >/dev/null
  call GET '/admin/realms/grp/groups/count?search=e&top=true' "${AUTH[@]}" >/dev/null
  call GET "/admin/realms/grp/groups/$ROOT" "${AUTH[@]}" >/dev/null
  call GET "/admin/realms/grp/groups/$ROOT/children?briefRepresentation=false" "${AUTH[@]}" >/dev/null
  call GET "/admin/realms/grp/groups/$ENG/children?first=0&max=5" "${AUTH[@]}" >/dev/null

  step "group role mappings"
  local READER WRITER
  READER=$(call GET /admin/realms/grp/roles/reader "${AUTH[@]}")
  WRITER=$(call GET /admin/realms/grp/roles/writer "${AUTH[@]}")
  call POST "/admin/realms/grp/groups/$ROOT/role-mappings/realm" "${AUTH[@]}" "${JS[@]}" -d "[$READER]" >/dev/null
  call POST "/admin/realms/grp/groups/$ENG/role-mappings/realm" "${AUTH[@]}" "${JS[@]}" -d "[$WRITER]" >/dev/null
  call GET "/admin/realms/grp/groups/$ENG/role-mappings" "${AUTH[@]}" >/dev/null
  call GET "/admin/realms/grp/groups/$ENG/role-mappings/realm/composite" "${AUTH[@]}" >/dev/null

  step "users and membership"
  local n
  for n in alice bob carol dave; do
    call POST /admin/realms/grp/users "${AUTH[@]}" "${JS[@]}" \
      -d "{\"username\":\"$n\",\"enabled\":true,\"email\":\"$n@example.org\",\"firstName\":\"${n^}\",\"lastName\":\"User\",\"credentials\":[{\"type\":\"password\",\"value\":\"$n\",\"temporary\":false}]}" >/dev/null
    ID=$(call GET "/admin/realms/grp/users?username=$n&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
    eval "U_$n=$ID"
  done
  call PUT "/admin/realms/grp/users/$U_alice/groups/$ENG" "${AUTH[@]}" >/dev/null
  call PUT "/admin/realms/grp/users/$U_bob/groups/$ENG" "${AUTH[@]}" >/dev/null
  call PUT "/admin/realms/grp/users/$U_carol/groups/$ROOT" "${AUTH[@]}" >/dev/null
  call PUT "/admin/realms/grp/users/$U_dave/groups/$PARTNERS" "${AUTH[@]}" >/dev/null
  call GET "/admin/realms/grp/groups/$ENG/members" "${AUTH[@]}" >/dev/null
  call GET "/admin/realms/grp/groups/$ROOT/members?briefRepresentation=false&first=0&max=10" "${AUTH[@]}" >/dev/null
  call GET "/admin/realms/grp/users/$U_alice/groups" "${AUTH[@]}" >/dev/null
  call GET "/admin/realms/grp/users/$U_alice/groups/count" "${AUTH[@]}" >/dev/null
  call GET '/admin/realms/grp/users?groupId='"$ENG" "${AUTH[@]}" >/dev/null 2>&1 || true
  call GET "/admin/realms/grp/users/$U_alice/role-mappings/realm/composite" "${AUTH[@]}" >/dev/null
  call POST "/admin/realms/grp/groups/$PARTNERS/children" "${AUTH[@]}" "${JS[@]}" -d "{\"id\":\"$ENG\"}" >/dev/null
  call POST /admin/realms/grp/groups "${AUTH[@]}" "${JS[@]}" -d '{"name":"company"}' >/dev/null

  step "logins, failures, offline tokens, sessions"
  local T OFFLINE
  T=$(call POST /realms/grp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=alice -d password=alice -d scope=openid)
  call POST /realms/grp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=alice -d password=wrong >/dev/null
  call POST /realms/grp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=nobody -d password=x >/dev/null
  OFFLINE=$(call POST /realms/grp/protocol/openid-connect/token -d grant_type=password -d client_id=app \
    -d client_secret=app-secret -d username=bob -d password=bob -d scope='openid offline_access' | json refresh_token)
  call POST /realms/grp/protocol/openid-connect/token -d grant_type=refresh_token -d client_id=app -d client_secret=app-secret \
    -d "refresh_token=$OFFLINE" >/dev/null
  call GET "/admin/realms/grp/users/$U_bob/offline-sessions/$(call GET /admin/realms/grp/clients?clientId=app "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')" "${AUTH[@]}" >/dev/null
  call GET "/admin/realms/grp/users/$U_alice/sessions" "${AUTH[@]}" >/dev/null
  call GET /admin/realms/grp/client-session-stats "${AUTH[@]}" >/dev/null
  call GET "/admin/realms/grp/users/$U_bob/consents" "${AUTH[@]}" >/dev/null
  call POST "/admin/realms/grp/users/$U_alice/logout" "${AUTH[@]}" >/dev/null

  step "events"
  call GET '/admin/realms/grp/events' "${AUTH[@]}" >/dev/null
  call GET '/admin/realms/grp/events?type=LOGIN_ERROR&type=LOGIN&first=0&max=20' "${AUTH[@]}" >/dev/null
  call GET "/admin/realms/grp/events?user=$U_alice&dateFrom=2020-01-01&client=app" "${AUTH[@]}" >/dev/null
  call GET '/admin/realms/grp/admin-events' "${AUTH[@]}" >/dev/null
  call GET '/admin/realms/grp/admin-events?operationTypes=CREATE&operationTypes=UPDATE&resourceTypes=GROUP&first=0&max=50' "${AUTH[@]}" >/dev/null
  call GET '/admin/realms/grp/admin-events?resourcePath=groups/*&dateFrom=2020-01-01&dateTo=2099-01-01' "${AUTH[@]}" >/dev/null
  call GET /admin/realms/grp/events/config "${AUTH[@]}" >/dev/null
  call PUT /admin/realms/grp/events/config "${AUTH[@]}" "${JS[@]}" \
    -d '{"eventsEnabled":true,"eventsExpiration":7200,"adminEventsEnabled":true,"adminEventsDetailsEnabled":false,"eventsListeners":["jboss-logging"]}' >/dev/null
  call POST "/admin/realms/grp/users/$U_dave/execute-actions-email" "${AUTH[@]}" "${JS[@]}" -d '["UPDATE_PASSWORD"]' >/dev/null

  step "partial export"
  call POST '/admin/realms/grp/partial-export?exportClients=true&exportGroupsAndRoles=true' "${AUTH[@]}" >/dev/null

  step "deletes"
  call DELETE "/admin/realms/grp/users/$U_alice/groups/$ENG" "${AUTH[@]}" >/dev/null
  call DELETE "/admin/realms/grp/groups/$ROOT" "${AUTH[@]}" >/dev/null
  call DELETE "/admin/realms/grp/groups/$PARTNERS" "${AUTH[@]}" >/dev/null
  call DELETE '/admin/realms/grp/events' "${AUTH[@]}" >/dev/null
  call DELETE '/admin/realms/grp/admin-events' "${AUTH[@]}" >/dev/null
  call DELETE "/admin/realms/grp/users/$U_dave" "${AUTH[@]}" >/dev/null
  call DELETE /admin/realms/grp "${AUTH[@]}" >/dev/null
}
