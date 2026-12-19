# Workload "ldap": user federation with an LDAP sidecar (upstream's embedded ApacheDS, as keycloak-rs's `ldap` scenario
# sidecar): a provider with mappers (user attribute, group, role, hardcoded attribute), connection tests, on-demand
# import by login, full and changed syncs (manual and periodic), mapper syncs both ways, writable edits (create,
# update, password, group and role changes, delete), read-only and unsynced modes, unlink, remove-imported, clear
# cache, a partial export. Sourced by tools/capture-trace.sh.
LDAP_NAME=${LDAP_NAME:-h2rs-ldap-$$}
LDAP_NET=${LDAP_NET:-h2rs-net-$$}
LDAP_IMAGE=${LDAP_IMAGE:-h2rs-ldap:26.5.3}

setup() {
  local dir
  dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/ldap
  docker image inspect "$LDAP_IMAGE" >/dev/null 2>&1 || docker build -q -t "$LDAP_IMAGE" "$dir" >&2
  docker network create "$LDAP_NET" >/dev/null
  docker run -d --name "$LDAP_NAME" --network "$LDAP_NET" -p 127.0.0.1::10389 \
    -v "$dir/users.ldif:/ldif/scenario.ldif:ro" "$LDAP_IMAGE" >/dev/null
  local port
  port=$(docker port "$LDAP_NAME" 10389/tcp | head -1 | sed 's/.*://')
  for _ in $(seq 1 120); do
    timeout 1 bash -c "exec 3<>/dev/tcp/127.0.0.1/$port" >/dev/null 2>&1 && break
    sleep 1
  done
  timeout 1 bash -c "exec 3<>/dev/tcp/127.0.0.1/$port"
  sleep 3
  RUN_ARGS=(--network "$LDAP_NET")
}

teardown() {
  docker rm -f -v "$LDAP_NAME" >/dev/null 2>&1 || true
  docker network rm "$LDAP_NET" >/dev/null 2>&1 || true
}

workload() {
  local R=/admin/realms/ldp ID FED
  local URL="ldap://$LDAP_NAME:10389"
  local BASE_CFG='"enabled":["true"],"priority":["0"],"vendor":["other"],"connectionUrl":["'$URL'"],"usersDn":["ou=People,dc=keycloak,dc=org"],"authType":["simple"],"bindDn":["uid=admin,ou=system"],"bindCredential":["secret"],"usernameLDAPAttribute":["uid"],"rdnLDAPAttribute":["uid"],"uuidLDAPAttribute":["entryUUID"],"userObjectClasses":["inetOrgPerson, organizationalPerson"],"searchScope":["1"],"pagination":["true"],"batchSizeForSync":["2"]'

  step "realm, client"
  call POST /admin/realms "${AUTH[@]}" "${JS[@]}" -d '{"realm":"ldp","enabled":true,"eventsEnabled":true,"adminEventsEnabled":true,"adminEventsDetailsEnabled":true}' >/dev/null
  call POST $R/clients "${AUTH[@]}" "${JS[@]}" \
    -d '{"clientId":"app","secret":"app-secret","publicClient":false,"directAccessGrantsEnabled":true,"redirectUris":["http://localhost/*"]}' >/dev/null
  call POST $R/roles "${AUTH[@]}" "${JS[@]}" -d '{"name":"kc-role"}' >/dev/null
  call POST $R/groups "${AUTH[@]}" "${JS[@]}" -d '{"name":"kc-group"}' >/dev/null
  local REALM_ID
  REALM_ID=$(call GET $R "${AUTH[@]}" | sed -n 's/^{"id":"\([^"]*\)".*/\1/p')

  step "connection tests"
  call POST $R/testLDAPConnection "${AUTH[@]}" "${JS[@]}" \
    -d '{"action":"testConnection","connectionUrl":"'$URL'","authType":"simple","bindDn":"uid=admin,ou=system","bindCredential":"secret","useTruststoreSpi":"ldapsOnly","connectionTimeout":"","startTls":""}' >/dev/null
  call POST $R/testLDAPConnection "${AUTH[@]}" "${JS[@]}" \
    -d '{"action":"testAuthentication","connectionUrl":"'$URL'","authType":"simple","bindDn":"uid=admin,ou=system","bindCredential":"secret","useTruststoreSpi":"ldapsOnly","connectionTimeout":"","startTls":""}' >/dev/null
  call POST $R/testLDAPConnection "${AUTH[@]}" "${JS[@]}" \
    -d '{"action":"testAuthentication","connectionUrl":"'$URL'","authType":"simple","bindDn":"uid=admin,ou=system","bindCredential":"wrong","useTruststoreSpi":"ldapsOnly"}' >/dev/null

  step "the provider (WRITABLE, registrations synced, periodic sync) with its default mappers"
  call POST $R/components "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"ldap","providerId":"ldap","providerType":"org.keycloak.storage.UserStorageProvider","parentId":"'$REALM_ID'","config":{'"$BASE_CFG"',"editMode":["WRITABLE"],"importEnabled":["true"],"syncRegistrations":["true"],"fullSyncPeriod":["-1"],"changedSyncPeriod":["-1"],"cachePolicy":["DEFAULT"]}}' >/dev/null
  FED=$(call GET "$R/components?parent=$REALM_ID&type=org.keycloak.storage.UserStorageProvider" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call GET "$R/components/$FED" "${AUTH[@]}" >/dev/null
  call GET "$R/components?parent=$FED&type=org.keycloak.storage.ldap.mappers.LDAPStorageMapper" "${AUTH[@]}" >/dev/null

  step "mappers"
  local M='"parentId":"'$FED'","providerType":"org.keycloak.storage.ldap.mappers.LDAPStorageMapper"'
  call POST $R/components "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"postal code","providerId":"user-attribute-ldap-mapper",'"$M"',"config":{"user.model.attribute":["postalCode"],"ldap.attribute":["postalCode"],"read.only":["false"],"always.read.value.from.ldap":["false"],"is.mandatory.in.ldap":["false"]}}' >/dev/null
  call POST $R/components "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"street","providerId":"user-attribute-ldap-mapper",'"$M"',"config":{"user.model.attribute":["street"],"ldap.attribute":["street"],"read.only":["false"],"always.read.value.from.ldap":["true"],"is.mandatory.in.ldap":["false"]}}' >/dev/null
  call POST $R/components "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"groups","providerId":"group-ldap-mapper",'"$M"',"config":{"membership.ldap.attribute":["member"],"membership.attribute.type":["DN"],"group.name.ldap.attribute":["cn"],"group.object.classes":["groupOfNames"],"user.roles.retrieve.strategy":["LOAD_GROUPS_BY_MEMBER_ATTRIBUTE"],"mapped.group.attributes":["description"],"ignore.missing.groups":["true"],"groups.dn":["ou=FlatGroups,dc=keycloak,dc=org"],"mode":["LDAP_ONLY"],"groups.path":["/"],"preserve.group.inheritance":["false"],"drop.non.existing.groups.during.sync":["false"]}}' >/dev/null
  call POST $R/components "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"realm roles","providerId":"role-ldap-mapper",'"$M"',"config":{"roles.dn":["ou=RealmRoles,dc=keycloak,dc=org"],"role.name.ldap.attribute":["cn"],"role.object.classes":["groupOfNames"],"membership.ldap.attribute":["member"],"membership.attribute.type":["DN"],"membership.user.ldap.attribute":["uid"],"user.roles.retrieve.strategy":["LOAD_ROLES_BY_MEMBER_ATTRIBUTE"],"mode":["LDAP_ONLY"],"use.realm.roles.mapping":["true"]}}' >/dev/null
  call POST $R/components "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"finance roles","providerId":"role-ldap-mapper",'"$M"',"config":{"roles.dn":["ou=FinanceRoles,dc=keycloak,dc=org"],"role.name.ldap.attribute":["cn"],"role.object.classes":["groupOfNames"],"membership.ldap.attribute":["member"],"membership.attribute.type":["DN"],"membership.user.ldap.attribute":["uid"],"user.roles.retrieve.strategy":["LOAD_ROLES_BY_MEMBER_ATTRIBUTE"],"mode":["READ_ONLY"],"use.realm.roles.mapping":["false"],"client.id":["app"]}}' >/dev/null
  call POST $R/components "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"hardcoded","providerId":"hardcoded-ldap-attribute-mapper",'"$M"',"config":{"ldap.attribute.name":["description"],"ldap.attribute.value":["created by keycloak"]}}' >/dev/null
  call GET "$R/components?parent=$FED&type=org.keycloak.storage.ldap.mappers.LDAPStorageMapper" "${AUTH[@]}" >/dev/null

  step "login imports a user on demand"
  call POST /realms/ldp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=jbrown -d password=password -d scope=openid >/dev/null
  call POST /realms/ldp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=jbrown -d password=wrong >/dev/null
  call POST /realms/ldp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=nobody -d password=x >/dev/null
  call GET "$R/users?username=jbrown&exact=true" "${AUTH[@]}" >/dev/null
  call GET "$R/users/count" "${AUTH[@]}" >/dev/null

  step "full sync, changed sync"
  call POST "$R/user-storage/$FED/sync?action=triggerFullSync" "${AUTH[@]}" >/dev/null
  call POST "$R/user-storage/$FED/sync?action=triggerChangedUsersSync" "${AUTH[@]}" >/dev/null
  call GET "$R/users?search=*&first=0&max=20" "${AUTH[@]}" >/dev/null
  call GET "$R/users/count" "${AUTH[@]}" >/dev/null
  local U_jbrown U_bwilson U_carol U_dave
  U_jbrown=$(call GET "$R/users?username=jbrown&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  U_bwilson=$(call GET "$R/users?username=bwilson&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  U_carol=$(call GET "$R/users?username=carol&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  U_dave=$(call GET "$R/users?username=dave&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call GET "$R/users/$U_jbrown" "${AUTH[@]}" >/dev/null
  call GET "$R/users/$U_dave" "${AUTH[@]}" >/dev/null
  call GET "$R/users?q=postalCode:10001" "${AUTH[@]}" >/dev/null
  call GET "$R/users?email=carol@keycloak.org&exact=true" "${AUTH[@]}" >/dev/null
  call GET "$R/users?firstName=Bruce&lastName=Wilson" "${AUTH[@]}" >/dev/null
  call GET "$R/users/$U_bwilson/role-mappings/realm" "${AUTH[@]}" >/dev/null
  call GET "$R/users/$U_jbrown/role-mappings" "${AUTH[@]}" >/dev/null
  call GET "$R/users/$U_jbrown/groups" "${AUTH[@]}" >/dev/null
  call GET "$R/users/$U_carol/credentials" "${AUTH[@]}" >/dev/null

  step "mapper syncs"
  local MID MNAME
  for MNAME in groups "realm roles" "finance roles"; do
    MID=$(call GET "$R/components?parent=$FED&type=org.keycloak.storage.ldap.mappers.LDAPStorageMapper&name=${MNAME// /%20}" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
    call POST "$R/user-storage/$FED/mappers/$MID/sync?direction=fedToKeycloak" "${AUTH[@]}" >/dev/null
    call POST "$R/user-storage/$FED/mappers/$MID/sync?direction=keycloakToFed" "${AUTH[@]}" >/dev/null
  done
  call GET "$R/groups" "${AUTH[@]}" >/dev/null
  call GET "$R/roles" "${AUTH[@]}" >/dev/null
  call GET "$R/users/$U_carol/groups" "${AUTH[@]}" >/dev/null
  call GET "$R/users/$U_jbrown/role-mappings/realm/composite" "${AUTH[@]}" >/dev/null

  step "writable edits"
  call POST $R/users "${AUTH[@]}" "${JS[@]}" \
    -d '{"username":"zed","enabled":true,"email":"zed@keycloak.org","firstName":"Zed","lastName":"Last","attributes":{"postalCode":["99999"]},"credentials":[{"type":"password","value":"zedpass","temporary":false}]}' >/dev/null
  local U_zed
  U_zed=$(call GET "$R/users?username=zed&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call GET "$R/users/$U_zed" "${AUTH[@]}" >/dev/null
  call POST /realms/ldp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=zed -d password=zedpass >/dev/null
  call PUT "$R/users/$U_zed" "${AUTH[@]}" "${JS[@]}" \
    -d '{"firstName":"Zedd","lastName":"Lastest","email":"zedd@keycloak.org","attributes":{"postalCode":["11111","22222"],"street":["Side 9"]}}' >/dev/null
  call PUT "$R/users/$U_carol" "${AUTH[@]}" "${JS[@]}" -d '{"firstName":"Caroline","attributes":{"postalCode":["10002"]}}' >/dev/null
  call PUT "$R/users/$U_bwilson/reset-password" "${AUTH[@]}" "${JS[@]}" -d '{"type":"password","value":"newpass","temporary":false}' >/dev/null
  call POST /realms/ldp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=bwilson -d password=newpass >/dev/null
  call POST /realms/ldp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=bwilson -d password=password >/dev/null
  call POST $R/users "${AUTH[@]}" "${JS[@]}" -d '{"username":"zed","enabled":true}' >/dev/null
  local GID ROLE
  GID=$(call GET "$R/groups?search=kc-group&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call PUT "$R/users/$U_zed/groups/$GID" "${AUTH[@]}" >/dev/null
  ROLE=$(call GET $R/roles/kc-role "${AUTH[@]}")
  call POST "$R/users/$U_zed/role-mappings/realm" "${AUTH[@]}" "${JS[@]}" -d "[$ROLE]" >/dev/null
  call GET "$R/users/$U_zed/role-mappings/realm/composite" "${AUTH[@]}" >/dev/null
  local LROLE
  LROLE=$(call GET "$R/roles/ldap-admin" "${AUTH[@]}")
  call POST "$R/users/$U_carol/role-mappings/realm" "${AUTH[@]}" "${JS[@]}" -d "[$LROLE]" >/dev/null
  call GET "$R/users/$U_carol/role-mappings/realm" "${AUTH[@]}" >/dev/null
  call DELETE "$R/users/$U_carol/role-mappings/realm" "${AUTH[@]}" "${JS[@]}" -d "[$LROLE]" >/dev/null
  local FGID
  FGID=$(call GET "$R/groups?search=f-three&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call PUT "$R/users/$U_jbrown/groups/$FGID" "${AUTH[@]}" >/dev/null
  call GET "$R/groups/$FGID/members" "${AUTH[@]}" >/dev/null
  call DELETE "$R/users/$U_dave/groups/$FGID" "${AUTH[@]}" >/dev/null
  call GET "$R/users/$U_dave/groups" "${AUTH[@]}" >/dev/null
  call DELETE "$R/users/$U_zed/groups/$GID" "${AUTH[@]}" >/dev/null
  call DELETE "$R/users/$U_zed" "${AUTH[@]}" >/dev/null
  call GET "$R/users/$U_zed" "${AUTH[@]}" >/dev/null
  call POST $R/clear-user-cache "${AUTH[@]}" >/dev/null
  call GET "$R/users/$U_carol" "${AUTH[@]}" >/dev/null

  step "periodic sync"
  call PUT "$R/components/$FED" "${AUTH[@]}" "${JS[@]}" \
    -d '{"id":"'$FED'","name":"ldap","providerId":"ldap","providerType":"org.keycloak.storage.UserStorageProvider","parentId":"'$REALM_ID'","config":{'"$BASE_CFG"',"editMode":["WRITABLE"],"importEnabled":["true"],"syncRegistrations":["true"],"fullSyncPeriod":["8"],"changedSyncPeriod":["4"],"cachePolicy":["DEFAULT"]}}' >/dev/null
  sleep 14
  call PUT "$R/components/$FED" "${AUTH[@]}" "${JS[@]}" \
    -d '{"id":"'$FED'","name":"ldap","providerId":"ldap","providerType":"org.keycloak.storage.UserStorageProvider","parentId":"'$REALM_ID'","config":{'"$BASE_CFG"',"editMode":["READ_ONLY"],"importEnabled":["true"],"syncRegistrations":["false"],"fullSyncPeriod":["-1"],"changedSyncPeriod":["-1"],"cachePolicy":["DEFAULT"]}}' >/dev/null

  step "read-only mode"
  call PUT "$R/users/$U_jbrown" "${AUTH[@]}" "${JS[@]}" -d '{"firstName":"Jim","email":"jim@keycloak.org"}' >/dev/null
  call PUT "$R/users/$U_jbrown/reset-password" "${AUTH[@]}" "${JS[@]}" -d '{"type":"password","value":"x","temporary":false}' >/dev/null
  call POST /realms/ldp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=jbrown -d password=password >/dev/null
  call POST "$R/user-storage/$FED/sync?action=triggerFullSync" "${AUTH[@]}" >/dev/null

  step "unsynced mode, unlink, remove imported"
  call PUT "$R/components/$FED" "${AUTH[@]}" "${JS[@]}" \
    -d '{"id":"'$FED'","name":"ldap","providerId":"ldap","providerType":"org.keycloak.storage.UserStorageProvider","parentId":"'$REALM_ID'","config":{'"$BASE_CFG"',"editMode":["UNSYNCED"],"importEnabled":["true"],"syncRegistrations":["false"],"fullSyncPeriod":["-1"],"changedSyncPeriod":["-1"],"cachePolicy":["DEFAULT"]}}' >/dev/null
  call PUT "$R/users/$U_bwilson/reset-password" "${AUTH[@]}" "${JS[@]}" -d '{"type":"password","value":"local","temporary":false}' >/dev/null
  call POST /realms/ldp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=bwilson -d password=local >/dev/null
  call POST "$R/user-storage/$FED/unlink-users" "${AUTH[@]}" >/dev/null
  call GET "$R/users?search=*" "${AUTH[@]}" >/dev/null
  call POST "$R/user-storage/$FED/remove-imported-users" "${AUTH[@]}" >/dev/null
  call GET "$R/users/count" "${AUTH[@]}" >/dev/null
  call POST /realms/ldp/protocol/openid-connect/token -d grant_type=password -d client_id=app -d client_secret=app-secret \
    -d username=erin -d password=password >/dev/null

  step "export, events"
  call POST "$R/partial-export?exportClients=true&exportGroupsAndRoles=true" "${AUTH[@]}" >/dev/null
  call GET "$R/events?first=0&max=30" "${AUTH[@]}" >/dev/null
  call GET "$R/admin-events?first=0&max=30" "${AUTH[@]}" >/dev/null

  step "deletes"
  call DELETE "$R/components/$FED" "${AUTH[@]}" >/dev/null
  call GET "$R/users/count" "${AUTH[@]}" >/dev/null
  call DELETE $R "${AUTH[@]}" >/dev/null
}
