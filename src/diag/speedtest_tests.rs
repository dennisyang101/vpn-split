use super::*;

fn sample(seconds: f64, connects: u32) -> Sample {
    Sample::parse(&format!(
        "10000000 {} 198.51.100.8 200 192.0.2.44 0.5 0 0 0 {connects}",
        seconds + 0.5
    ))
    .unwrap()
}

#[test]
fn aggregate_excludes_warmup_and_weights_bytes_not_individual_rates() {
    let mut result = Measurement::default();
    result.add(sample(20.0, 1), true);
    for seconds in [1.0, 2.0, 3.0] {
        result.add(sample(seconds, 0), false);
    }
    assert_eq!(result.effective, 3);
    assert_eq!(result.seconds, 6.0);
    assert_eq!(result.mbps(), 40.0);
    assert!(result.complete());
}

#[test]
fn reconnects_are_warmups_not_effective_samples() {
    let mut result = Measurement::default();
    result.add(sample(20.0, 1), true);
    result.add(sample(20.0, 1), false);
    result.add(sample(2.0, 0), false);
    assert_eq!(result.effective, 1);
    assert_eq!(result.seconds, 2.0);
    assert!(!result.valid());
    result.add(sample(20.0, 0), true);
    assert_eq!(result.seconds, 2.0);
}

#[test]
fn minimum_sample_count_and_duration_are_both_required() {
    let mut result = Measurement::default();
    result.add(sample(10.0, 0), false);
    assert!(!result.valid());
    assert!(!result.complete());
    let mut result = Measurement::default();
    for _ in 0..3 {
        result.add(sample(0.25, 0), false);
    }
    assert!(!result.valid());
    result.add(sample(0.25, 0), false);
    assert!(result.valid());
    assert!(!result.complete());
    result.add(sample(4.0, 0), false);
    assert!(result.complete());
}

#[test]
fn rejects_incomplete_http_invalid_addresses_and_inconsistent_timings() {
    let valid = "10000000 2 198.51.100.8 200 192.0.2.44 0.5 0.01 0.1 0.2 0";
    assert!(Sample::parse(valid).is_some());
    for (from, to) in [
        ("10000000", "9999999"),
        ("200", "403"),
        ("200", "503"),
        ("198.51.100.8", "bad"),
        ("192.0.2.44", "bad"),
        (" 2 ", " NaN "),
        (" 2 ", " inf "),
        (" 2 ", " -1 "),
        (" 2 ", " 0.5 "),
        ("0.5", "2.5"),
        ("0.01", "0.3"),
        ("0.1 ", "0.4 "),
        (" 0.2 ", " 0.7 "),
    ] {
        assert!(
            Sample::parse(&valid.replacen(from, to, 1)).is_none(),
            "{from} -> {to}"
        );
    }
    assert!(Sample::parse(&(valid.to_owned() + " extra")).is_none());
    assert!(Sample::parse("").is_none());
}

#[test]
fn reused_connection_can_report_dns_lookup_but_zero_connect_and_tls() {
    let sample = Sample::parse(
        "10000000 0.244798 198.51.100.8 200 192.0.2.44 0.047874 0.000014 0.000000 0.000000 0",
    );
    assert!(sample.is_some());
}
