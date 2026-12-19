# Workload "authz": authorization services (resources, scopes, policies, permissions, evaluation), organizations with
# members and domains, an identity provider with mappers, key components, and a session that expires. Sourced by
# tools/capture-trace.sh.
workload() {
  local R=/admin/realms/az
  step "realm"
  call POST /admin/realms "${AUTH[@]}" "${JS[@]}" \
    -d '{"realm":"az","enabled":true,"organizationsEnabled":true,"ssoSessionIdleTimeout":30,"ssoSessionMaxLifespan":600,"accessTokenLifespan":60}' >/dev/null
  call POST $R/clients "${AUTH[@]}" "${JS[@]}" \
    -d '{"clientId":"rs","secret":"rs-secret","publicClient":false,"serviceAccountsEnabled":true,"directAccessGrantsEnabled":true,"authorizationServicesEnabled":true,"redirectUris":["http://localhost/*"]}' >/dev/null
  local RS
  RS=$(call GET "$R/clients?clientId=rs" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call POST $R/roles "${AUTH[@]}" "${JS[@]}" -d '{"name":"manager"}' >/dev/null
  call POST $R/users "${AUTH[@]}" "${JS[@]}" \
    -d '{"username":"erin","enabled":true,"email":"erin@acme.test","credentials":[{"type":"password","value":"erin","temporary":false}]}' >/dev/null
  call POST $R/users "${AUTH[@]}" "${JS[@]}" \
    -d '{"username":"frank","enabled":true,"email":"frank@other.test","credentials":[{"type":"password","value":"frank","temporary":false}]}' >/dev/null
  local ERIN FRANK
  ERIN=$(call GET "$R/users?username=erin&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  FRANK=$(call GET "$R/users?username=frank&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')

  step "authorization services"
  local A="$R/clients/$RS/authz/resource-server"
  call GET "$A" "${AUTH[@]}" >/dev/null
  call GET "$A/settings" "${AUTH[@]}" >/dev/null
  call POST "$A/scope" "${AUTH[@]}" "${JS[@]}" -d '{"name":"view"}' >/dev/null
  call POST "$A/scope" "${AUTH[@]}" "${JS[@]}" -d '{"name":"edit","displayName":"Edit things"}' >/dev/null
  call POST "$A/resource" "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"doc","type":"urn:rs:doc","uris":["/doc/*","/docs"],"ownerManagedAccess":false,"attributes":{"lvl":["1","2"]},"scopes":[{"name":"view"},{"name":"edit"}]}' >/dev/null
  call POST "$A/resource" "${AUTH[@]}" "${JS[@]}" -d '{"name":"report","scopes":[{"name":"view"}]}' >/dev/null
  call POST "$A/policy/role" "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"managers","logic":"POSITIVE","decisionStrategy":"UNANIMOUS","roles":[{"id":"manager","required":false}]}' >/dev/null 2>&1
  local MR
  MR=$(call GET $R/roles/manager "${AUTH[@]}" | sed -n 's/^{"id":"\([^"]*\)".*/\1/p')
  call POST "$A/policy/role" "${AUTH[@]}" "${JS[@]}" \
    -d "{\"name\":\"managers2\",\"logic\":\"POSITIVE\",\"decisionStrategy\":\"UNANIMOUS\",\"roles\":[{\"id\":\"$MR\",\"required\":false}]}" >/dev/null
  call POST "$A/policy/user" "${AUTH[@]}" "${JS[@]}" \
    -d "{\"name\":\"erin-only\",\"logic\":\"POSITIVE\",\"users\":[\"$ERIN\"]}" >/dev/null
  call POST "$A/policy/time" "${AUTH[@]}" "${JS[@]}" -d '{"name":"always","notBefore":"2020-01-01 00:00:00","notOnOrAfter":"2099-01-01 00:00:00"}' >/dev/null
  call POST "$A/policy/js" "${AUTH[@]}" "${JS[@]}" -d '{"name":"js-allow","code":"$evaluation.grant();"}' >/dev/null
  local P_ERIN P_MGR
  P_ERIN=$(call GET "$A/policy?name=erin-only" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  P_MGR=$(call GET "$A/policy?name=managers2" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call POST "$A/permission/resource" "${AUTH[@]}" "${JS[@]}" \
    -d "{\"name\":\"doc-perm\",\"decisionStrategy\":\"AFFIRMATIVE\",\"resources\":[\"doc\"],\"policies\":[\"$P_ERIN\",\"$P_MGR\"]}" >/dev/null
  call POST "$A/permission/scope" "${AUTH[@]}" "${JS[@]}" \
    -d "{\"name\":\"edit-perm\",\"decisionStrategy\":\"UNANIMOUS\",\"resources\":[\"doc\"],\"scopes\":[\"edit\"],\"policies\":[\"$P_ERIN\"]}" >/dev/null
  call GET "$A/resource" "${AUTH[@]}" >/dev/null
  call GET "$A/resource?deep=true&first=0&max=10&name=do" "${AUTH[@]}" >/dev/null
  call GET "$A/resource?type=urn:rs:doc&uri=/docs&scope=view" "${AUTH[@]}" >/dev/null
  call GET "$A/scope?name=ed" "${AUTH[@]}" >/dev/null
  call GET "$A/policy" "${AUTH[@]}" >/dev/null
  call GET "$A/policy?name=m&first=0&max=5&permission=false" "${AUTH[@]}" >/dev/null
  call GET "$A/policy?permission=true&resource=doc" "${AUTH[@]}" >/dev/null
  call GET "$A/permission?name=doc" "${AUTH[@]}" >/dev/null
  call GET "$A/policy/$P_ERIN/dependentPolicies" "${AUTH[@]}" >/dev/null
  call GET "$A/policy/$P_ERIN/associatedPolicies" "${AUTH[@]}" >/dev/null
  call GET "$A/policy/$P_ERIN/resources" "${AUTH[@]}" >/dev/null
  call GET "$A/policy/$P_ERIN/scopes" "${AUTH[@]}" >/dev/null
  call GET "$A/policy/providers" "${AUTH[@]}" >/dev/null
  call POST "$A/policy/evaluate" "${AUTH[@]}" "${JS[@]}" \
    -d "{\"userId\":\"$ERIN\",\"clientId\":\"$RS\",\"roleIds\":[],\"resources\":[{\"name\":\"doc\",\"scopes\":[{\"name\":\"view\"},{\"name\":\"edit\"}]}],\"entitlements\":false,\"context\":{\"attributes\":{}}}" >/dev/null
  call GET "$A/import" "${AUTH[@]}" >/dev/null 2>&1 || true
  local TOK
  TOK=$(call POST /realms/az/protocol/openid-connect/token -d grant_type=password -d client_id=rs -d client_secret=rs-secret \
    -d username=erin -d password=erin | json access_token)
  call POST /realms/az/protocol/openid-connect/token -H "Authorization: Bearer $TOK" \
    -d grant_type=urn:ietf:params:oauth:grant-type:uma-ticket -d audience=rs >/dev/null
  call POST /realms/az/protocol/openid-connect/token -H "Authorization: Bearer $TOK" \
    -d grant_type=urn:ietf:params:oauth:grant-type:uma-ticket -d audience=rs -d permission=doc#edit -d response_mode=decision >/dev/null
  call POST /realms/az/authz/protection/permission/ticket -H 'Content-Type: application/json' >/dev/null
  call PUT "$A/resource/$(call GET "$A/resource?name=report" "${AUTH[@]}" | sed -n 's/^\["\([^"]*\)".*/\1/p')" "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"report","displayName":"Report","scopes":[{"name":"view"},{"name":"edit"}]}' >/dev/null
  call PUT "$A" "${AUTH[@]}" "${JS[@]}" -d '{"policyEnforcementMode":"PERMISSIVE","allowRemoteResourceManagement":true,"decisionStrategy":"AFFIRMATIVE"}' >/dev/null

  step "organizations"
  call POST $R/organizations "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"Acme","alias":"acme","description":"Acme Inc","domains":[{"name":"acme.test","verified":true}],"attributes":{"tier":["gold"]}}' >/dev/null
  call POST $R/organizations "${AUTH[@]}" "${JS[@]}" -d '{"name":"Other","alias":"other","domains":[{"name":"other.test"}]}' >/dev/null
  local ORG
  ORG=$(call GET "$R/organizations?search=Acme" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call GET "$R/organizations" "${AUTH[@]}" >/dev/null
  call GET "$R/organizations?q=tier:gold&first=0&max=10" "${AUTH[@]}" >/dev/null
  call GET "$R/organizations?exact=true&search=Other" "${AUTH[@]}" >/dev/null
  call GET "$R/organizations/count" "${AUTH[@]}" >/dev/null 2>&1 || true
  call GET "$R/organizations/$ORG" "${AUTH[@]}" >/dev/null
  call POST "$R/organizations/$ORG/members" "${AUTH[@]}" "${JS[@]}" -d "\"$ERIN\"" >/dev/null
  call POST "$R/organizations/$ORG/members" "${AUTH[@]}" "${JS[@]}" -d "\"$FRANK\"" >/dev/null
  call GET "$R/organizations/$ORG/members" "${AUTH[@]}" >/dev/null
  call GET "$R/organizations/$ORG/members?search=erin&exact=false&first=0&max=5&membershipType=MANAGED" "${AUTH[@]}" >/dev/null
  call GET "$R/organizations/$ORG/members/count" "${AUTH[@]}" >/dev/null
  call GET "$R/organizations/$ORG/members/$ERIN" "${AUTH[@]}" >/dev/null
  call GET "$R/organizations/$ORG/members/$ERIN/organizations" "${AUTH[@]}" >/dev/null
  call GET "$R/organizations/members/$ERIN/organizations" "${AUTH[@]}" >/dev/null
  call GET "$R/users/$ERIN/organizations" "${AUTH[@]}" >/dev/null
  call GET "$R/users?q=&search=erin" "${AUTH[@]}" >/dev/null
  call PUT "$R/organizations/$ORG" "${AUTH[@]}" "${JS[@]}" \
    -d "{\"id\":\"$ORG\",\"name\":\"Acme\",\"alias\":\"acme\",\"description\":\"Acme, updated\",\"domains\":[{\"name\":\"acme.test\",\"verified\":true},{\"name\":\"acme.example\"}],\"attributes\":{\"tier\":[\"platinum\"]}}" >/dev/null
  call POST "$R/organizations/$ORG/members/invite-existing-user" "${AUTH[@]}" -d "id=$ERIN" >/dev/null
  call GET "$R/organizations/$ORG/identity-providers" "${AUTH[@]}" >/dev/null

  step "identity provider, mappers, components"
  call POST $R/identity-provider/instances "${AUTH[@]}" "${JS[@]}" \
    -d '{"alias":"corp","providerId":"oidc","enabled":true,"config":{"authorizationUrl":"https://idp.invalid/auth","tokenUrl":"https://idp.invalid/token","clientId":"kc","clientSecret":"s","clientAuthMethod":"client_secret_post"}}' >/dev/null
  call POST $R/identity-provider/instances/corp/mappers "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"dept","identityProviderAlias":"corp","identityProviderMapper":"oidc-user-attribute-idp-mapper","config":{"claim":"dept","user.attribute":"dept","syncMode":"INHERIT"}}' >/dev/null
  call GET $R/identity-provider/instances "${AUTH[@]}" >/dev/null
  call GET $R/identity-provider/instances/corp/mappers "${AUTH[@]}" >/dev/null
  call POST "$R/organizations/$ORG/identity-providers" "${AUTH[@]}" "${JS[@]}" -d '"corp"' >/dev/null
  call GET "$R/organizations/$ORG/identity-providers/corp" "${AUTH[@]}" >/dev/null
  call POST $R/components "${AUTH[@]}" "${JS[@]}" \
    -d "{\"name\":\"rsa2\",\"providerId\":\"rsa-generated\",\"providerType\":\"org.keycloak.keys.KeyProvider\",\"parentId\":\"az\",\"config\":{\"priority\":[\"150\"],\"keySize\":[\"2048\"]}}" >/dev/null
  call GET "$R/components?type=org.keycloak.keys.KeyProvider" "${AUTH[@]}" >/dev/null
  call GET "$R/keys" "${AUTH[@]}" >/dev/null
  call POST "$R/authentication/flows" "${AUTH[@]}" "${JS[@]}" -d '{"alias":"custom","providerId":"basic-flow","topLevel":true,"builtIn":false}' >/dev/null
  call POST "$R/authentication/flows/custom/executions/execution" "${AUTH[@]}" "${JS[@]}" -d '{"provider":"auth-cookie"}' >/dev/null
  call GET "$R/authentication/flows/custom/executions" "${AUTH[@]}" >/dev/null

  step "sessions that expire"
  local T REFRESH
  T=$(call POST /realms/az/protocol/openid-connect/token -d grant_type=password -d client_id=rs -d client_secret=rs-secret \
    -d username=frank -d password=frank -d scope='openid offline_access')
  REFRESH=$(printf '%s' "$T" | json refresh_token)
  call GET "$R/users/$FRANK/sessions" "${AUTH[@]}" >/dev/null
  call GET "$R/users/$FRANK/offline-sessions/$RS" "${AUTH[@]}" >/dev/null
  call GET "$R/clients/$RS/user-sessions" "${AUTH[@]}" >/dev/null
  call GET "$R/clients/$RS/offline-sessions" "${AUTH[@]}" >/dev/null
  call GET "$R/clients/$RS/session-count" "${AUTH[@]}" >/dev/null
  call GET "$R/clients/$RS/offline-session-count" "${AUTH[@]}" >/dev/null
  sleep 45
  call POST /realms/az/protocol/openid-connect/token -d grant_type=refresh_token -d client_id=rs -d client_secret=rs-secret \
    -d "refresh_token=$REFRESH" >/dev/null
  call GET "$R/users/$FRANK/sessions" "${AUTH[@]}" >/dev/null
  call POST "$R/logout-all" "${AUTH[@]}" >/dev/null
  call POST "$R/push-revocation" "${AUTH[@]}" >/dev/null
  call POST "$R/clear-user-cache" "${AUTH[@]}" >/dev/null

  step "realm export and deletes"
  call POST "$R/partial-export?exportClients=true&exportGroupsAndRoles=true" "${AUTH[@]}" >/dev/null
  call DELETE "$R/organizations/$ORG/members/$FRANK" "${AUTH[@]}" >/dev/null
  call DELETE "$R/organizations/$ORG/identity-providers/corp" "${AUTH[@]}" >/dev/null
  call DELETE "$R/organizations/$ORG" "${AUTH[@]}" >/dev/null
  call DELETE "$A/policy/$P_ERIN" "${AUTH[@]}" >/dev/null
  call DELETE "$R/clients/$RS" "${AUTH[@]}" >/dev/null
  call DELETE $R "${AUTH[@]}" >/dev/null
}
