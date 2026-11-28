pub(super) fn report(elapsed: i128) {
    breenix_suite::suite::value("compare-ns", elapsed as i64, "ns", Some((0, 500_000_000)));
}
