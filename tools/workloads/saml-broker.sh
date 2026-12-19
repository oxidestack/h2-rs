# Workload "saml-broker": three protocol paths in one trace. (1) SAML: a SAML client in realm `ida`, signed in through
# the browser flow with IdP-initiated and SP-initiated (redirect and POST binding) requests, a SAML logout, the IdP
# and client descriptors, a client created from an entity descriptor. (2) Identity brokering: realm `idb` with an OIDC
# identity provider that points at realm `ida` of the same server; a first broker login (user created and linked), a
# second login through the existing link, mappers, token retrieval, link removal. (3) Offline-session expiry: realm
# `off` with short idle and maximum lifetimes, and Keycloak's scheduled cleanup task at a short interval
# (`--spi-scheduled--interval`); the workload waits past the interval and sessions disappear. Sourced by
# tools/capture-trace.sh; needs python3 (deflate for the SAML redirect binding).
SCHEDULED_INTERVAL=${SCHEDULED_INTERVAL:-5}
START_ARGS=("--spi-scheduled--interval=$SCHEDULED_INTERVAL")

# internal address of Keycloak inside its own container: what the server itself calls (token and jwks of the IdP)
SELF=http://localhost:8080

# browse <jar> <GET|POST> <url> [curl args...]: one browser request, redirects within $BASE followed by hand. Leaves
# the last answer in $LAST_BODY (file), $LAST_URL, $LAST_STATUS and $LAST_LOCATION (set when it leaves $BASE).
browse() {
  local jar=$1 m=$2 url=$3; shift 3
  local n=0 hdr=$WORK/hdr LAST_M=$m
  LAST_LOCATION=
  while :; do
    LAST_STATUS=$(curl -sS -o "$LAST_BODY" -D "$hdr" -w '%{http_code}' -b "$jar" -c "$jar" -X "$LAST_M" "$url" "$@")
    LAST_URL=$url
    echo "$LAST_M ${url%%\?*} -> $LAST_STATUS" >> "$LOG"
    case $LAST_STATUS in
      30[1237])
        local loc
        loc=$(sed -n 's/^[Ll]ocation: *\(.*\)\r$/\1/p' "$hdr" | head -1)
        case $loc in
          "$BASE"*) url=$loc; LAST_M=GET; set -- ;;
          *) LAST_LOCATION=$loc; return 0 ;;
        esac ;;
      *) return 0 ;;
    esac
    n=$((n+1)); [ $n -lt 20 ] || return 1
  done
}

# html_attr <regex-for-the-tag-start> <attr>: value of an attribute of the first matching tag in $LAST_BODY, unescaped
html_attr() {
  python3 -I - "$LAST_BODY" "$1" "$2" <<'PY'
import html, re, sys
text = open(sys.argv[1], encoding="utf-8").read()
for tag in re.findall(r"<[^>]*>", text, re.S):
    if re.search(sys.argv[2], tag, re.S):
        m = re.search(r'\b' + sys.argv[3] + r'="([^"]*)"', tag, re.S)
        if m:
            print(html.unescape(m.group(1)))
            break
PY
}

# login_form <jar> <user> <password>: submits the Keycloak login page now in $LAST_BODY
login_form() {
  local action
  action=$(html_attr '<form[^>]*id="kc-form-login"' action)
  if [ -z "$action" ]; then echo "(no login form at ${LAST_URL%%\?*})" >> "$LOG"; return 0; fi
  browse "$1" POST "$action" --data-urlencode "username=$2" --data-urlencode "password=$3" -d credentialId=
}

# saml_request <redirect|post> <xml>: the SAMLRequest parameter value for the binding
saml_request() {
  python3 -I -c '
import base64, sys, urllib.parse, zlib
xml = sys.argv[2].encode()
if sys.argv[1] == "redirect":
    c = zlib.compressobj(9, zlib.DEFLATED, -15)
    xml = c.compress(xml) + c.flush()
print(base64.b64encode(xml).decode() if sys.argv[1] == "post" else urllib.parse.quote(base64.b64encode(xml).decode(), safe=""))
' "$1" "$2"
}

# saml_field <field> <regex>: a regular-expression group from the decoded SAMLResponse in $LAST_BODY
saml_decoded() {
  python3 -I - "$LAST_BODY" <<'PY'
import base64, html, re, sys
text = open(sys.argv[1], encoding="utf-8").read()
m = re.search(r'name="SAML(?:Response|Request)"\s+value="([^"]*)"', text)
print(base64.b64decode(html.unescape(m.group(1))).decode() if m else "")
PY
}

setup() {
  WORK=$(mktemp -d)
  LAST_BODY=$WORK/body
}

teardown() {
  rm -rf "${WORK:-}"
}

# reauth: a fresh admin token (the master realm's access tokens live 60 s; this workload runs for minutes)
reauth() {
  local t
  t=$(call POST /realms/master/protocol/openid-connect/token \
    -d grant_type=password -d client_id=admin-cli -d username=admin -d password=admin | json access_token)
  AUTH=(-H "Authorization: Bearer $t")
}

workload() {
  local A=/admin/realms/ida B=/admin/realms/idb O=/admin/realms/off
  local AUTHR=$BASE/realms/ida SP_ENTITY=urn:sp1 U1 CODE LOC SID
  local JAR1=$WORK/j1 JAR2=$WORK/j2 JAR3=$WORK/j3 JAR4=$WORK/j4

  step "realm ida (SAML client, OIDC client for the broker), a user"
  call POST /admin/realms "${AUTH[@]}" "${JS[@]}" -d '{"realm":"ida","enabled":true,"eventsEnabled":true,"adminEventsEnabled":true,"adminEventsDetailsEnabled":true,"enabledEventTypes":["LOGIN","LOGIN_ERROR","LOGOUT","CODE_TO_TOKEN","REFRESH_TOKEN","UPDATE_PROFILE"]}' >/dev/null
  call POST $A/users "${AUTH[@]}" "${JS[@]}" \
    -d '{"username":"una","enabled":true,"email":"una@example.org","firstName":"Una","lastName":"One","emailVerified":true,"credentials":[{"type":"password","value":"una","temporary":false}]}' >/dev/null
  call POST $A/clients "${AUTH[@]}" "${JS[@]}" \
    -d '{"clientId":"broker-b","secret":"broker-secret","publicClient":false,"standardFlowEnabled":true,"redirectUris":["http://127.0.0.1*"],"attributes":{"post.logout.redirect.uris":"http://localhost/*"}}' >/dev/null

  step "SAML client: created through the API, mappers, descriptors"
  call POST $A/clients "${AUTH[@]}" "${JS[@]}" \
    -d '{"clientId":"'$SP_ENTITY'","name":"SP one","protocol":"saml","enabled":true,"frontchannelLogout":true,"redirectUris":["http://sp.example/*"],"baseUrl":"http://sp.example/","attributes":{"saml.authnstatement":"true","saml.server.signature":"true","saml.assertion.signature":"false","saml.client.signature":"false","saml.force.post.binding":"true","saml_name_id_format":"username","saml_idp_initiated_sso_url_name":"sp1","saml_assertion_consumer_url_post":"http://sp.example/acs","saml_single_logout_service_url_post":"http://sp.example/slo","saml_single_logout_service_url_redirect":"http://sp.example/slo","saml.signature.algorithm":"RSA_SHA256","saml_signature_canonicalization_method":"http://www.w3.org/2001/10/xml-exc-c14n#"}}' >/dev/null
  local SPID
  SPID=$(call GET "$A/clients?clientId=$SP_ENTITY" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call GET "$A/clients/$SPID" "${AUTH[@]}" >/dev/null
  call POST "$A/clients/$SPID/protocol-mappers/models" "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"dept","protocol":"saml","protocolMapper":"saml-user-attribute-mapper","config":{"user.attribute":"dept","attribute.name":"dept","attribute.nameformat":"Basic","friendly.name":"dept"}}' >/dev/null
  call POST "$A/clients/$SPID/protocol-mappers/models" "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"email","protocol":"saml","protocolMapper":"saml-user-property-mapper","config":{"user.attribute":"email","attribute.name":"email","attribute.nameformat":"Basic"}}' >/dev/null
  call GET "$A/clients/$SPID/protocol-mappers/models" "${AUTH[@]}" >/dev/null
  call GET "$A/clients/$SPID/installation/providers/saml-idp-descriptor" "${AUTH[@]}" >/dev/null
  call GET "$A/clients/$SPID/installation/providers/saml-sp-descriptor" "${AUTH[@]}" >/dev/null
  call GET "$A/clients/$SPID/installation/providers/keycloak-saml" "${AUTH[@]}" >/dev/null
  call GET /realms/ida/protocol/saml/descriptor >/dev/null
  call GET /realms/ida/.well-known/openid-configuration >/dev/null

  step "SAML client created from an entity descriptor"
  local IAT
  IAT=$(call POST $A/clients-initial-access "${AUTH[@]}" "${JS[@]}" -d '{"count":1,"expiration":0}' | json token)
  call POST /realms/ida/clients-registrations/saml2-entity-descriptor -H "Authorization: Bearer $IAT" -H 'Content-Type: application/xml' \
    -d '<?xml version="1.0"?><EntityDescriptor xmlns="urn:oasis:names:tc:SAML:2.0:metadata" entityID="urn:sp2"><SPSSODescriptor AuthnRequestsSigned="false" WantAssertionsSigned="false" protocolSupportEnumeration="urn:oasis:names:tc:SAML:2.0:protocol"><SingleLogoutService Binding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST" Location="http://sp2.example/slo"/><NameIDFormat>urn:oasis:names:tc:SAML:2.0:nameid-format:persistent</NameIDFormat><AssertionConsumerService Binding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST" Location="http://sp2.example/acs" index="1" isDefault="true"/></SPSSODescriptor></EntityDescriptor>' >/dev/null
  call GET "$A/clients?clientId=urn:sp2" "${AUTH[@]}" >/dev/null

  step "SAML login, IdP-initiated"
  browse "$JAR1" GET "$AUTHR/protocol/saml/clients/sp1"
  login_form "$JAR1" una wrong
  login_form "$JAR1" una una
  local ASSERT
  ASSERT=$(saml_decoded)
  echo "SAMLResponse issuer/assertion present: $(printf '%s' "$ASSERT" | grep -c '<saml:Assertion')" >> "$LOG"
  SID=$(printf '%s' "$ASSERT" | sed -n 's/.*SessionIndex="\([^"]*\)".*/\1/p')
  local NAMEID
  NAMEID=$(printf '%s' "$ASSERT" | sed -n 's/.*<saml:NameID[^>]*>\([^<]*\)<.*/\1/p')

  step "SAML login, SP-initiated (redirect binding)"
  local AUTHN='<samlp:AuthnRequest xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="ID_h2rs_1" Version="2.0" IssueInstant="2026-01-01T00:00:00Z" AssertionConsumerServiceURL="http://sp.example/acs" ProtocolBinding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST"><saml:Issuer>'$SP_ENTITY'</saml:Issuer></samlp:AuthnRequest>'
  browse "$JAR2" GET "$AUTHR/protocol/saml?SAMLRequest=$(saml_request redirect "$AUTHN")&RelayState=rs1"
  login_form "$JAR2" una una
  # the existing session answers the second request without a login page
  browse "$JAR2" GET "$AUTHR/protocol/saml?SAMLRequest=$(saml_request redirect "$AUTHN")&RelayState=rs2"

  step "SAML login, SP-initiated (POST binding), unknown client"
  browse "$JAR3" POST "$AUTHR/protocol/saml" --data-urlencode "SAMLRequest=$(saml_request post "$AUTHN")" -d RelayState=rs3
  login_form "$JAR3" una una
  browse "$JAR4" GET "$AUTHR/protocol/saml?SAMLRequest=$(saml_request redirect "${AUTHN//$SP_ENTITY/urn:unknown}")"

  step "SAML logout (SP-initiated LogoutRequest, redirect binding)"
  local LOGOUT='<samlp:LogoutRequest xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="ID_h2rs_2" Version="2.0" IssueInstant="2026-01-01T00:00:00Z" Destination="'$AUTHR'/protocol/saml"><saml:Issuer>'$SP_ENTITY'</saml:Issuer><saml:NameID Format="urn:oasis:names:tc:SAML:2.0:nameid-format:transient">'${NAMEID:-una}'</saml:NameID><samlp:SessionIndex>'$SID'</samlp:SessionIndex></samlp:LogoutRequest>'
  browse "$JAR1" GET "$AUTHR/protocol/saml?SAMLRequest=$(saml_request redirect "$LOGOUT")&RelayState=lo1"
  browse "$JAR2" GET "$AUTHR/protocol/openid-connect/logout?client_id=broker-b&post_logout_redirect_uri=http%3A%2F%2Flocalhost%2Fbye" >/dev/null || true
  U1=$(call GET "$A/users?username=una&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call GET "$A/users/$U1/sessions" "${AUTH[@]}" >/dev/null
  call POST "$A/users/$U1/logout" "${AUTH[@]}" >/dev/null
  call GET "$A/clients/$SPID/user-sessions" "${AUTH[@]}" >/dev/null
  call GET "$A/events?type=LOGIN" "${AUTH[@]}" >/dev/null
  call GET "$A/admin-events" "${AUTH[@]}" >/dev/null

  reauth
  step "realm idb: OIDC identity provider pointing at realm ida, mappers"
  call POST /admin/realms "${AUTH[@]}" "${JS[@]}" -d '{"realm":"idb","enabled":true,"eventsEnabled":true}' >/dev/null
  call POST $B/clients "${AUTH[@]}" "${JS[@]}" \
    -d '{"clientId":"app-b","secret":"app-b-secret","publicClient":false,"standardFlowEnabled":true,"redirectUris":["http://localhost/*"]}' >/dev/null
  call POST $B/identity-provider/instances "${AUTH[@]}" "${JS[@]}" \
    -d '{"alias":"ida","providerId":"oidc","enabled":true,"trustEmail":true,"storeToken":true,"addReadTokenRoleOnCreate":true,"config":{"clientId":"broker-b","clientSecret":"broker-secret","clientAuthMethod":"client_secret_post","authorizationUrl":"'$AUTHR'/protocol/openid-connect/auth","tokenUrl":"'$SELF'/realms/ida/protocol/openid-connect/token","logoutUrl":"'$AUTHR'/protocol/openid-connect/logout","userInfoUrl":"'$SELF'/realms/ida/protocol/openid-connect/userinfo","jwksUrl":"'$SELF'/realms/ida/protocol/openid-connect/certs","useJwksUrl":"true","validateSignature":"true","disableUserInfo":"true","defaultScope":"openid profile email","syncMode":"FORCE","pkceEnabled":"false"}}' >/dev/null
  call GET $B/identity-provider/instances/ida "${AUTH[@]}" >/dev/null
  call GET $B/identity-provider/instances "${AUTH[@]}" >/dev/null
  call POST $B/identity-provider/import-config "${AUTH[@]}" "${JS[@]}" \
    -d '{"providerId":"oidc","fromUrl":"'$SELF'/realms/ida/.well-known/openid-configuration"}' >/dev/null
  call POST $B/identity-provider/instances/ida/mappers "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"brokered","identityProviderAlias":"ida","identityProviderMapper":"hardcoded-attribute-idp-mapper","config":{"syncMode":"INHERIT","attribute":"origin","attribute.value":"ida"}}' >/dev/null
  call POST $B/roles "${AUTH[@]}" "${JS[@]}" -d '{"name":"brokered-user"}' >/dev/null
  call POST $B/identity-provider/instances/ida/mappers "${AUTH[@]}" "${JS[@]}" \
    -d '{"name":"role","identityProviderAlias":"ida","identityProviderMapper":"oidc-hardcoded-role-idp-mapper","config":{"syncMode":"INHERIT","role":"brokered-user"}}' >/dev/null
  call GET $B/identity-provider/instances/ida/mappers "${AUTH[@]}" >/dev/null
  call GET $B/authentication/flows "${AUTH[@]}" >/dev/null
  call GET "/realms/idb/.well-known/openid-configuration" >/dev/null

  step "first broker login: the user is created in idb and linked"
  local JARB=$WORK/jb JARB2=$WORK/jb2
  local ROPEN="/realms/idb/protocol/openid-connect/auth?client_id=app-b&response_type=code&scope=openid&redirect_uri=http%3A%2F%2Flocalhost%2Fcb&state=s1"
  browse "$JARB" GET "$BASE$ROPEN"
  local IDPLINK
  IDPLINK=$(html_attr 'id="social-ida"' href)
  browse "$JARB" GET "$BASE$IDPLINK"
  login_form "$JARB" una una
  echo "brokered code present: $(printf '%s' "$LAST_LOCATION" | grep -c 'code=')" >> "$LOG"
  CODE=$(printf '%s' "$LAST_LOCATION" | sed -n 's/.*[?&]code=\([^&]*\).*/\1/p')
  local T ACCESS
  T=$(call POST /realms/idb/protocol/openid-connect/token -d grant_type=authorization_code -d client_id=app-b \
    -d client_secret=app-b-secret -d "code=$CODE" -d 'redirect_uri=http://localhost/cb')
  ACCESS=$(printf '%s' "$T" | json access_token)
  call GET /realms/idb/protocol/openid-connect/userinfo -H "Authorization: Bearer $ACCESS" >/dev/null

  reauth
  step "the brokered user, its link and roles; stored IdP token"
  local UB
  UB=$(call GET "$B/users?username=una&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call GET "$B/users/$UB" "${AUTH[@]}" >/dev/null
  call GET "$B/users/$UB/federated-identity" "${AUTH[@]}" >/dev/null
  call GET "$B/users/$UB/role-mappings" "${AUTH[@]}" >/dev/null
  call GET "$B/users/$UB/sessions" "${AUTH[@]}" >/dev/null
  call GET "/realms/idb/broker/ida/token" -H "Authorization: Bearer $ACCESS" >/dev/null

  step "second login through the existing link (a new browser)"
  browse "$JARB2" GET "$BASE$ROPEN"
  IDPLINK=$(html_attr 'id="social-ida"' href)
  browse "$JARB2" GET "$BASE$IDPLINK"
  login_form "$JARB2" una una
  CODE=$(printf '%s' "$LAST_LOCATION" | sed -n 's/.*[?&]code=\([^&]*\).*/\1/p')
  call POST /realms/idb/protocol/openid-connect/token -d grant_type=authorization_code -d client_id=app-b \
    -d client_secret=app-b-secret -d "code=$CODE" -d 'redirect_uri=http://localhost/cb' >/dev/null

  step "a failed broker login (wrong password at the IdP), an unknown alias, a disabled IdP"
  local JARB3=$WORK/jb3
  browse "$JARB3" GET "$BASE$ROPEN"
  IDPLINK=$(html_attr 'id="social-ida"' href)
  browse "$JARB3" GET "$BASE$IDPLINK"
  login_form "$JARB3" una wrong
  browse "$JARB3" GET "$BASE/realms/idb/broker/nope/login?client_id=app-b&tab_id=x&session_code=y"
  call PUT $B/identity-provider/instances/ida "${AUTH[@]}" "${JS[@]}" \
    -d '{"alias":"ida","providerId":"oidc","enabled":false,"config":{"clientId":"broker-b"}}' >/dev/null
  call GET "$B/identity-provider/instances/ida" "${AUTH[@]}" >/dev/null

  step "admin: link and unlink a federated identity, delete the user, delete the IdP and mappers"
  call DELETE "$B/users/$UB/federated-identity/ida" "${AUTH[@]}" >/dev/null
  call POST "$B/users/$UB/federated-identity/ida" "${AUTH[@]}" "${JS[@]}" -d '{"userId":"manual-id","userName":"una"}' >/dev/null
  call DELETE "$B/users/$UB" "${AUTH[@]}" >/dev/null
  call DELETE $B/identity-provider/instances/ida "${AUTH[@]}" >/dev/null

  reauth
  step "realm off: short lifetimes; offline tokens; the scheduled cleanup removes the sessions"
  call POST /admin/realms "${AUTH[@]}" "${JS[@]}" \
    -d '{"realm":"off","enabled":true,"ssoSessionIdleTimeout":12,"ssoSessionMaxLifespan":20,"offlineSessionIdleTimeout":15,"offlineSessionMaxLifespanEnabled":true,"offlineSessionMaxLifespan":40,"accessTokenLifespan":5,"eventsEnabled":true,"eventsExpiration":10,"adminEventsEnabled":true}' >/dev/null
  call GET $O "${AUTH[@]}" >/dev/null
  # rows the scheduled cleanup removes as well: events (eventsExpiration above) and an initial access token
  call POST $O/clients-initial-access "${AUTH[@]}" "${JS[@]}" -d '{"count":5,"expiration":8}' >/dev/null
  call POST $O/clients "${AUTH[@]}" "${JS[@]}" \
    -d '{"clientId":"off-app","secret":"off-secret","publicClient":false,"directAccessGrantsEnabled":true,"serviceAccountsEnabled":false,"redirectUris":["http://localhost/*"]}' >/dev/null
  local I
  for I in 1 2 3; do
    call POST $O/users "${AUTH[@]}" "${JS[@]}" \
      -d '{"username":"ox'$I'","enabled":true,"email":"ox'$I'@example.org","firstName":"O","lastName":"'$I'","credentials":[{"type":"password","value":"ox'$I'","temporary":false}]}' >/dev/null
  done
  local TO1 TO2 TO3 R1 R2 R3 TS
  tok() { call POST /realms/off/protocol/openid-connect/token -d grant_type=password -d client_id=off-app -d client_secret=off-secret \
    -d "username=$1" -d "password=$1" -d scope="openid offline_access"; }
  rt() { printf '%s' "$1" | json refresh_token; }
  TO1=$(tok ox1); TO2=$(tok ox2); TO3=$(tok ox3)
  R1=$(rt "$TO1"); R2=$(rt "$TO2"); R3=$(rt "$TO3")
  TS=$(date +%s)
  U1=$(call GET "$O/users?username=ox1&exact=true" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')
  call GET "$O/users/$U1/offline-sessions/$(call GET "$O/clients?clientId=off-app" "${AUTH[@]}" | sed -n 's/^\[{"id":"\([^"]*\)".*/\1/p')" "${AUTH[@]}" >/dev/null
  call GET "$O/users/$U1/consents" "${AUTH[@]}" >/dev/null
  call GET "$O/client-session-stats" "${AUTH[@]}" >/dev/null
  # an online session as well (password grant without offline_access)
  call POST /realms/off/protocol/openid-connect/token -d grant_type=password -d client_id=off-app -d client_secret=off-secret \
    -d username=ox1 -d password=ox1 -d scope=openid >/dev/null

  step "ox2's offline token is refreshed within the idle timeout (keeps its session), ox1 and ox3 are left to expire"
  sleep 9
  R2=$(rt "$(call POST /realms/off/protocol/openid-connect/token -d grant_type=refresh_token -d client_id=off-app -d client_secret=off-secret -d "refresh_token=$R2")")
  sleep 9
  R2=$(rt "$(call POST /realms/off/protocol/openid-connect/token -d grant_type=refresh_token -d client_id=off-app -d client_secret=off-secret -d "refresh_token=$R2")")
  # now ~18 s after the logins: ox1 and ox3 are past the 15 s idle timeout; wait past two cleanup intervals
  sleep $((SCHEDULED_INTERVAL * 2 + 2))
  reauth
  call GET "$O/client-session-stats" "${AUTH[@]}" >/dev/null
  call POST /realms/off/protocol/openid-connect/token -d grant_type=refresh_token -d client_id=off-app -d client_secret=off-secret -d "refresh_token=$R1" >/dev/null
  call POST /realms/off/protocol/openid-connect/token -d grant_type=refresh_token -d client_id=off-app -d client_secret=off-secret -d "refresh_token=$R3" >/dev/null
  R2=$(rt "$(call POST /realms/off/protocol/openid-connect/token -d grant_type=refresh_token -d client_id=off-app -d client_secret=off-secret -d "refresh_token=$R2")")
  call GET "$O/users/$U1/offline-sessions/x" "${AUTH[@]}" >/dev/null

  step "past the offline maximum lifespan the refreshed session goes too"
  sleep 6
  R2=$(rt "$(call POST /realms/off/protocol/openid-connect/token -d grant_type=refresh_token -d client_id=off-app -d client_secret=off-secret -d "refresh_token=$R2")")
  local NOW
  NOW=$(date +%s)
  # the session was created at $TS, its maximum lifespan is 40 s, its idle timeout (15 s) was renewed just now
  [ $((NOW - TS)) -ge 41 ] || sleep $((41 - (NOW - TS)))
  sleep $((SCHEDULED_INTERVAL + 2))
  call POST /realms/off/protocol/openid-connect/token -d grant_type=refresh_token -d client_id=off-app -d client_secret=off-secret -d "refresh_token=$R2" >/dev/null
  reauth
  call GET "$O/client-session-stats" "${AUTH[@]}" >/dev/null
  call GET "$O/sessions" "${AUTH[@]}" >/dev/null || true

  step "deletes"
  reauth
  call DELETE $O "${AUTH[@]}" >/dev/null
  call DELETE $B "${AUTH[@]}" >/dev/null
  call DELETE $A "${AUTH[@]}" >/dev/null
}
