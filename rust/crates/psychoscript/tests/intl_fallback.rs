//! `toLocale*String` and `localeCompare` without the `intl` cargo feature: what the default build gives for `en-US`,
//! whatever the locale and options, and code unit order.
#![cfg(not(feature = "intl"))]

use psychoscript::Runtime;
use serde_json::json;

#[test]
fn numbers_format_as_en_us_whatever_the_locale() {
    let rt = Runtime::make();
    assert_eq!(
        rt.execute(
            r#"return [
                (1234567.89).toLocaleString("de-DE"),
                (1 / 3).toLocaleString(),
                (1234.5678).toLocaleString(),
                (999).toLocaleString(),
                (-1234.5).toLocaleString(),
                (-0).toLocaleString(),
                (-0.0001).toLocaleString(),
                (1e21).toLocaleString(),
                (NaN).toLocaleString(),
                (-Infinity).toLocaleString(),
                (12345678901234567890n).toLocaleString("fr-FR"),
                (-123n).toLocaleString(),
            ]"#
        )
        .json()
        .unwrap(),
        json!([
            "1,234,567.89",
            "0.333",
            "1,234.568",
            "999",
            "-1,234.5",
            "-0",
            "-0",
            "1,000,000,000,000,000,000,000",
            "NaN",
            "-∞",
            "12,345,678,901,234,567,890",
            "-123",
        ])
    );
}

// Dates made from local fields, so the expected text is the same in every time zone.
#[test]
fn dates_format_as_en_us_whatever_the_locale() {
    let rt = Runtime::make();
    assert_eq!(
        rt.execute(
            r#"return [
                new Date(2020, 0, 5, 0, 7, 9).toLocaleString("de-DE"),
                new Date(2020, 11, 25, 12, 0, 0).toLocaleString(),
                new Date(2020, 0, 5, 13, 5, 9).toLocaleTimeString("de-DE"),
                new Date(2020, 0, 5, 13, 5, 9).toLocaleDateString("de-DE"),
                new Date(-2, 11, 31, 12).toLocaleDateString(),
                new Date(NaN).toLocaleString(),
            ]"#
        )
        .json()
        .unwrap(),
        json!([
            "1/5/2020, 12:07:09 AM",
            "12/25/2020, 12:00:00 PM",
            "1:05:09 PM",
            "1/5/2020",
            "12/31/3",
            "Invalid Date",
        ])
    );
}

#[test]
fn locale_compare_orders_by_code_unit() {
    let rt = Runtime::make();
    assert_eq!(
        rt.execute(
            r#"return [
                "B".localeCompare("a"),
                "ä".localeCompare("z", "de-DE"),
                "a".localeCompare("a"),
                "\u{1F600}".localeCompare("\uFFFF"),
            ]"#
        )
        .json()
        .unwrap(),
        json!([-1, 1, 0, -1])
    );
}
