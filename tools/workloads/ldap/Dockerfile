# The `ldap` scenario sidecar: upstream's embedded ApacheDS (`org.keycloak.util.ldap.LDAPEmbeddedServer`,
# util/embedded-ldap at 26.5.3), the directory upstream's own LDAP tests run against, so its default tree, its users
# and its bind DN (`uid=admin,ou=system` / `secret`, ldap-connection.properties) carry over unchanged. Built by
# tests/common/ldap.rs on first use as keycloak-rs-ldap:26.5.3; the image Makefile's upstream jobs already use.
FROM maven:3.9.16-eclipse-temurin-21-noble
WORKDIR /ldap
COPY pom.xml .
RUN mvn -q -B dependency:copy-dependencies -DincludeScope=runtime -DoutputDirectory=/ldap/lib \
    && rm -rf /root/.m2
COPY default-users.ldif /ldif/default-users.ldif
EXPOSE 10389
# The scenario's LDIF is copied to /ldif/scenario.ldif before the container starts; LDAP_LDIF names another one.
ENV LDAP_LDIF=/ldif/scenario.ldif
ENTRYPOINT ["sh", "-c", "exec java -Dldap.host=0.0.0.0 -Dldap.port=10389 -Dldap.ldif=\"$LDAP_LDIF\" -cp '/ldap/lib/*' org.keycloak.util.ldap.LDAPEmbeddedServer"]
