use crate::range::Range;
use anyhow::{anyhow, Result};
use serde_json::Value;

pub fn export(range: &Range, grain: &str, summary: &Value) -> Result<(String, String)> {
    const COLUMNS:&str="date,calls,standard_calls,fast_calls,unknown_tier_calls,input_tokens,uncached_input_tokens,cached_input_tokens,cache_write_input_tokens,output_tokens,reasoning_output_tokens,total_tokens,api_usd_known,standard_api_usd_known,fast_surcharge_usd,unknown_fast_price_calls,credits_known,tier_coverage_percent,unknown_price_calls,inferred_price_calls,price_mode";
    let mut csv = format!("\u{feff}{COLUMNS}\r\n");
    for row in summary[grain]
        .as_array()
        .ok_or_else(|| anyhow!("Missing report rows"))?
    {
        for (i, field) in COLUMNS.split(',').enumerate() {
            if i > 0 {
                csv.push(',')
            }
            if field == "price_mode" {
                csv.push_str(&range.price_mode);
                continue;
            }
            let value = &row[if field == "date" { "key" } else { field }];
            match value {
                Value::Null => {}
                Value::String(s) if s.contains([',', '\r', '\n', '"']) => {
                    csv.push('"');
                    csv.push_str(&s.replace('"', "\"\""));
                    csv.push('"');
                }
                Value::String(s) => csv.push_str(s),
                _ => csv.push_str(&value.to_string()),
            }
        }
        csv.push_str("\r\n")
    }
    let file = format!(
        "codex-token-report-{}-{}-{}-{}-{}-{grain}.csv",
        range.start.as_deref().unwrap_or("all"),
        range.start_time.replace(':', ""),
        range.end.as_deref().unwrap_or("all"),
        range.end_time.replace(':', ""),
        range.price_mode
    );
    Ok((file, csv))
}
