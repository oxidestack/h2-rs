//! `TestSecurity` (H2 2.3.230 `org.h2.test.unit.TestSecurity`), the part visible through SQL. Upstream calls
//! `SHA256.getHash`, `getPBKDF2`, `getHMAC`, `SHA3`, `CipherFactory.getBlockCipher` (AES, FOG) directly; the SHA-256
//! vectors are what SQL's `HASH('SHA256', ...)` answers, `testSHA3` becomes `HASH('SHA3-n', ...)` against values
//! tools/h2-2.3.230.jar answered for the same input (upstream compares `SHA3` with the JDK's `MessageDigest` on random
//! bytes), and `testConnectWithHash` is `PASSWORD_HASH=TRUE` with the user-password hash `SHA256.getKeyPasswordHash`
//! gives (probed on the jar: `938454b7...4858` for SA / sa, which h2-rs's own `key_password_hash` must equal).
//! `testPBKDF2`, `testHMAC`, `testAES` and `testBlockCiphers` call `org.h2.security` classes (and `CipherFactory`'s `FOG`
//! cipher) with no SQL or embedded-API form: out of scope, see tests/upstream-methods.txt.

use h2database::jdbc::JdbcConnection;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_hex(conn: &JdbcConnection, algorithm: &str, argument: &str) -> String {
    let mut stat = conn.create_statement();
    let rs = stat.execute_query(&format!("SELECT HASH('{algorithm}', {argument})")).unwrap();
    hex(&rs.get_bytes(0, 0).unwrap())
}

fn connection() -> JdbcConnection {
    JdbcConnection::connect("jdbc:h2:mem:testSecurity", "", "").unwrap()
}

#[test]
fn test_connect_with_hash() {
    let mut conn = JdbcConnection::connect("jdbc:h2:mem:testSecurityHash", "sa", "sa").unwrap();
    let pwd = hex(&h2database::util::sha256::key_password_hash("SA", "sa"));
    assert_eq!(pwd, "938454b7198501bb5f3f4a39f9522ec887c687b1ecd33d7bc0fef83e4c214858");
    let mut conn2 = JdbcConnection::connect("jdbc:h2:mem:testSecurityHash;PASSWORD_HASH=TRUE", "sa", &pwd).unwrap();
    conn.close().unwrap();
    conn2.close().unwrap();
}

#[test]
fn test_one_sha() {
    let conn = connection();
    // getHashString
    for (data, expected) in [
        ("", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
        ("19", "68aa2e2ee5dff96e3355e6c7ee373e3d6a4e17f75f9518d843709c0c9bc3e3d4"),
        ("e3d72570dcdd787ce3887ab2cd684652", "175ee69b02ba9b58e2b0a5fd13819cea573f3940a94f825128cf4209beabb4e8"),
    ] {
        assert_eq!(hash_hex(&conn, "SHA-256", &format!("X'{data}'")), expected, "{data}");
    }
    // checkSHA256
    let thirty = "123456789012345678901234567890";
    let long = format!("{thirty}12345678901234567890{thirty}");
    for (message, expected) in [
        ("", "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855"),
        ("a", "CA978112CA1BBDCAFAC231B39A23DC4DA786EFF8147C4E72B9807785AFEE48BB"),
        ("abc", "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"),
        ("message digest", "F7846F55CF23E14EEBEAB5B4E1550CAD5B509E3348FBC4EFA3A1413D393CB650"),
        ("abcdefghijklmnopqrstuvwxyz", "71C480DF93D6AE2F1EFAD1447C66C9525E316218CF51FC8D9ED832F2DAF18B73"),
        (
            "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
            "248D6A61D20638B8E5C026930C3E6039A33CE45964FF2167F6ECEDD419DB06C1",
        ),
        (long.as_str(), "F371BC4A311F2B009EEF952DD83CA80E2B60026C8E935592D0F9C308453C813E"),
    ] {
        let actual = hash_hex(&conn, "SHA256", &format!("STRINGTOUTF8('{message}')")).to_uppercase();
        assert_eq!(actual, expected, "{message}");
    }
}

#[test]
fn test_sha3() {
    let conn = connection();
    let input = "X'000102030405060708090a0b0c0d0e0f'";
    for (algorithm, expected) in [
        ("SHA3-224", "31f77b0c661546dc776a938983a2a10a2eadbc8d33d4a82863933f12"),
        ("SHA3-256", "39462d2a2320f8da572a97b0b39473d4312e0228b23e2c2fe0ae9b6c67f2343c"),
        (
            "SHA3-384",
            "788be9032a1ea3dea20f24ac5197342274c8affc9ad07cbbe37bf1cdb32dc3a70a1c447c81abfa49210d8c1724ea2941",
        ),
        (
            "SHA3-512",
            "b1241c96b35ee185e39a58e5b481925be53b3ec31b5d082366021b5d7df5b832e0951a239cd0a337dbba6de2d3a0948105c3120a074a450799aa2547e700eb1c",
        ),
    ] {
        assert_eq!(hash_hex(&conn, algorithm, input), expected, "{algorithm}");
    }
}
