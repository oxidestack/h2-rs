# tzdata-main

TZif files of the five zones whose tzdata main form has a negative daylight saving save (Europe/Dublin,
Europe/Prague, Africa/Casablanca, Africa/El_Aaiun, Africa/Windhoek), copied unchanged from `/usr/share/zoneinfo` of
the CI image `rust:1.98.0-trixie` (Debian package `tzdata` 2026b-0+deb13u1). The tz database is in the public domain.

`java21.txt` holds what Java 21 (`ZoneId.of(zone).getRules()`, Corretto 21.0.11) answers for `getOffset` and
`isDaylightSavings` at each listed instant; `tests/test_functions.rs`
(`daylight_saving_of_negative_save_zones_is_the_jdks`) checks `ZoneRules` against it.
