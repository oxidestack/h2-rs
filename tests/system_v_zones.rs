//! The 13 `SystemV/*` zones of the JDK's tz database (`TestDateStorage.testAllTimeZones` sets each of them). Debian's and
//! macOS's tzdata do not ship them (tzdata dropped the `systemv` file in 2020b), so h2-rs bundles them
//! (`src/util/systemv/`) and `ZoneRules::load` must answer as the JDK does on every host.
use h2database::util::zone_rules::ZoneRules;

#[test]
fn system_v_zones_are_the_jdks() {
    let golden = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/systemv/java.txt"),
    )
    .unwrap();
    let (mut checked, mut zones) = (0, 0);
    let mut bad = Vec::new();
    for line in golden.lines().filter(|l| !l.starts_with('#')) {
        let mut parts = line.split(' ');
        let zone = parts.next().unwrap();
        let rules = ZoneRules::load(zone).unwrap_or_else(|| panic!("{zone} does not load"));
        zones += 1;
        for case in parts {
            let v: Vec<i64> = case.split(':').map(|x| x.parse().unwrap()).collect();
            let got = (rules.offset_utc(v[0]) as i64, rules.is_daylight_savings(v[0]) as i64);
            checked += 1;
            if got != (v[1], v[2]) {
                bad.push(format!("{zone} {}: got {got:?}, Java {:?}", v[0], (v[1], v[2])));
            }
        }
    }
    assert_eq!(zones, 13);
    assert!(checked > 10_000, "{checked}");
    assert!(bad.is_empty(), "{} of {checked}:\n{}", bad.len(), bad[..bad.len().min(20)].join("\n"));
}
