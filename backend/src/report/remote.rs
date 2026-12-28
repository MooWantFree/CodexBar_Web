//! Public price sources. A partial refresh must never erase the last good table.
use super::{
    cached,
    credits::credit_model,
    metadata, now,
    store::{self, Catalog},
    CATALOG_KEY, CREDIT_KEY, SPEED_KEY,
};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use regex::Regex;
use reqwest::{blocking::Client, redirect::Policy};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    time::Duration,
};

pub(super) const MODELS_URL: &str = "https://models.dev/api.json";
const SPEED_URL: &str = "https://learn.chatgpt.com/docs/pricing.md";
const SPEED_SOURCE: &str = "https://learn.chatgpt.com/docs/pricing#speed-multipliers";
const TOKEN_SOURCE: &str = "https://learn.chatgpt.com/docs/pricing#token-rates";

fn fetch(c: &Connection, url: &str, limit: u64, timeout: u64) -> Result<String> {
    let policy = if url == MODELS_URL {
        Policy::custom(|redirect| {
            if redirect.previous().len() < 10
                && redirect.url().scheme() == "https"
                && redirect.url().host_str() == Some("models.dev")
            {
                redirect.follow()
            } else {
                redirect.error("价格目录被重定向到非允许域名")
            }
        })
    } else {
        Policy::none()
    };
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(timeout))
        .user_agent("codex-token-report")
        .redirect(policy);
    if let Some(proxy) = metadata(c, "settings.proxy_url")?.filter(|p| !p.is_empty()) {
        builder = builder.proxy(reqwest::Proxy::all(proxy)?);
    }
    let response = builder.build()?.get(url).send()?.error_for_status()?;
    ensure!(response.status().is_success(), "请求价格表失败");
    let mut body = Vec::new();
    response.take(limit + 1).read_to_end(&mut body)?;
    ensure!(body.len() <= limit as usize, "价格目录过大");
    Ok(String::from_utf8(body)?.replace("\r\n", "\n"))
}

fn num(v: &Value) -> Result<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    let n = v
        .as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .context("价格不是有效数字")?;
    ensure!(n.is_finite() && n >= 0., "价格必须是有限的非负数");
    Ok(json!(n))
}
fn prices(cost: &Value) -> Result<Value> {
    Ok(
        json!({"input":num(&cost["input"])?,"output":num(&cost["output"])?,
        "cached_input":num(&cost["cache_read"])?,"cache_write":num(&cost["cache_write"])?}),
    )
}
pub(super) fn parse_model(model: &str, catalog: &Value) -> Result<Value> {
    let row = &catalog["openai"]["models"][model];
    ensure!(row.is_object(), "models.dev 未提供该 OpenAI 模型");
    let cost = &row["cost"];
    ensure!(cost.is_object(), "模型缺少价格");
    let rates = prices(cost)?;
    ensure!(
        !rates["input"].is_null() && !rates["output"].is_null(),
        "模型缺少 input/output 价格"
    );
    let mut result = json!({"api_usd":rates,"display_name":row["name"].as_str().filter(|s|!s.is_empty()).unwrap_or(model)});
    if let Some(tiers) = cost["tiers"].as_array() {
        for tier in tiers {
            if tier["tier"]["type"] == "context" {
                if let Some(size) = tier["tier"]["size"].as_i64() {
                    ensure!(size > 0, "长上下文阈值无效");
                    result["context_threshold"] = json!(size);
                    result["api_usd_long_context"] = prices(tier)?;
                    return Ok(result);
                }
            }
        }
    }
    if cost["context_over_200k"].is_object() {
        result["context_threshold"] = json!(200000);
        result["api_usd_long_context"] = prices(&cost["context_over_200k"])?;
    }
    Ok(result)
}

fn section(doc: &str, title: &str) -> Result<String> {
    let mut lines = doc.lines();
    ensure!(
        lines.any(|line| line.trim_end() == title),
        "OpenAI pricing page is missing {title}"
    );
    Ok(lines
        .take_while(|line| !line.starts_with("## "))
        .collect::<Vec<_>>()
        .join("\n"))
}
fn markdown_rows(table: &str, cols: usize) -> Result<Vec<Vec<String>>> {
    let mut rows = table
        .lines()
        .filter_map(|line| line.trim().strip_prefix('|'))
        .map(|line| {
            line.strip_suffix('|')
                .unwrap_or(line)
                .split('|')
                .map(|s| s.trim().to_owned())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let sep = Regex::new(r"^:?-+:?$")?;
    ensure!(
        rows.len() > 2 && rows[1].len() == cols && rows[1].iter().all(|s| sep.is_match(s)),
        "Missing table header separator"
    );
    rows.remove(1);
    Ok(rows)
}
fn positive(n: &str) -> Result<f64> {
    let n = n.replace(',', "").parse::<f64>()?;
    ensure!(n.is_finite() && n > 0., "Expected a positive finite rate");
    Ok(n)
}

pub(super) fn speed_table(doc: &str) -> Result<Value> {
    let body = section(doc, "## Speed multipliers")?;
    let mode = Regex::new(r"(?m)^[ \t]*(Fast|Ultrafast)[ \t]*$")?;
    let matches: Vec<_> = mode.find_iter(&body).collect();
    ensure!(
        matches.len() == 2
            && matches[0].as_str().trim() == "Fast"
            && matches[1].as_str().trim() == "Ultrafast",
        "Missing Fast or Ultrafast table"
    );
    let mut scheduled = HashMap::new();
    let flattened = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let changes = Regex::new(
        r"\\?\* For (.+?), .*?\bcosts? (\d+(?:\.\d+)?)[x×] starting ([A-Z][a-z]+ \d{1,2}, \d{4}) \(Pacific time\)",
    )?;
    let names = Regex::new(r",\s*(?:and\s+)?|\s+and\s+")?;
    for m in changes.captures_iter(&flattened) {
        let date = NaiveDate::parse_from_str(&m[3], "%B %d, %Y")?
            .and_hms_opt(0, 0, 0)
            .unwrap();
        let stamp = chrono_tz::America::Los_Angeles
            .from_local_datetime(&date)
            .earliest()
            .context("Invalid promotion start")?
            .with_timezone(&Utc)
            .to_rfc3339();
        for name in names.split(&m[1]) {
            scheduled.insert(
                name.to_owned(),
                json!({"multiplier":positive(&m[2])?,"effective_at":stamp}),
            );
        }
    }
    let included = Regex::new(r"^(\d+(?:\.\d+)?)[x×]$")?;
    let credits = Regex::new(r"^(\d+(?:\.\d+)?)[x×](?:\\?\*\s*/\s*(\d+(?:\.\d+)?)[x×])?$")?;
    let br = Regex::new(r"(?i)<br\s*/?>")?;
    let model = Regex::new(r"(?i)^[a-z0-9][a-z0-9.-]*(?: [a-z0-9][a-z0-9.-]*)*$")?;
    let mut table = json!({});
    for (i, mode) in ["fast", "ultrafast"].iter().enumerate() {
        let block = &body[matches[i].end()..matches.get(i + 1).map_or(body.len(), |m| m.start())];
        let rows = markdown_rows(block, 3)?;
        ensure!(
            rows[0] == ["Model", "Included usage", "Credits / PAYG"],
            "Unexpected speed columns"
        );
        let mut seen = HashSet::new();
        for row in rows.iter().skip(1) {
            ensure!(row.len() == 3, "Invalid speed row");
            let inc = included
                .captures(&row[1])
                .context("Invalid included usage multiplier")?;
            let cr = credits
                .captures(&row[2])
                .context("Invalid purchased credit multiplier")?;
            for item in br.split(&row[0]) {
                let name = item.split_whitespace().collect::<Vec<_>>().join(" ");
                let key = name.to_lowercase().replace(' ', "-");
                ensure!(
                    model.is_match(&name) && seen.insert(key.clone()),
                    "Invalid or duplicate model"
                );
                let mut rates =
                    json!({"included_usage":positive(&inc[1])?,"credits":positive(&cr[1])?});
                if let Some(next) = cr.get(2) {
                    let change = scheduled
                        .get(&name)
                        .context("Missing Credits change date")?;
                    ensure!(
                        change["multiplier"] == positive(next.as_str())?,
                        "Missing Credits change date"
                    );
                    rates["credits_change"] = change.clone();
                }
                if table[&key].is_null() {
                    table[&key] = json!({"display_name":name});
                }
                table[&key][*mode] = rates;
            }
        }
    }
    Ok(table)
}

fn html_rows(section: &str) -> Result<Vec<Vec<String>>> {
    let table = Regex::new(r"(?is)<table\b[^>]*>(.*?)</table>")?;
    let tables = table.captures_iter(section).collect::<Vec<_>>();
    ensure!(tables.len() == 1, "Expected one complete credit rate table");
    let body = &tables[0][1];
    let tags = Regex::new(r"(?is)<(/?)([a-z0-9]+)\b[^>]*>|[^<]+")?;
    let mut rows = Vec::new();
    let mut row: Option<Vec<String>> = None;
    let mut cell: Option<String> = None;
    let mut footer = false;
    for part in tags.captures_iter(body) {
        let Some(tag) = part.get(2) else {
            if let Some(v) = &mut cell {
                v.push_str(
                    &part[0]
                        .replace("&nbsp;", " ")
                        .replace("&#160;", " ")
                        .replace("&#x2011;", "-")
                        .replace("&#8209;", "-"),
                );
            }
            continue;
        };
        let closing = &part[1] == "/";
        let tag = tag.as_str().to_ascii_lowercase();
        if tag == "tfoot" {
            footer = !closing;
            continue;
        }
        if footer {
            continue;
        }
        match (tag.as_str(), closing) {
            ("tr", false) => {
                ensure!(row.is_none(), "Unclosed credit rate row");
                row = Some(Vec::new());
            }
            ("td" | "th", false) => {
                ensure!(
                    row.is_some() && cell.is_none(),
                    "Malformed credit rate cell"
                );
                cell = Some(String::new());
            }
            ("td" | "th", true) => {
                row.as_mut()
                    .context("Unexpected cell")?
                    .push(cell.take().context("Malformed credit rate cell")?);
            }
            ("tr", true) => {
                ensure!(cell.is_none(), "Malformed credit rate row");
                rows.push(row.take().context("Unexpected row")?);
            }
            _ => {}
        }
    }
    ensure!(
        !footer && row.is_none() && cell.is_none(),
        "Incomplete credit rate table"
    );
    Ok(rows)
}

pub(super) fn token_table(doc: &str) -> Result<Value> {
    let body = section(doc, "## Token rates")?;
    let mut rows = if Regex::new(r"(?i)<table\b")?.is_match(&body) {
        html_rows(&body)?
    } else {
        markdown_rows(&body, 4)?
    };
    for cell in rows.iter_mut().flatten() {
        *cell = cell
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
    }
    ensure!(
        !rows.is_empty()
            && rows[0]
                == [
                    "credits per 1m tokens",
                    "input tokens",
                    "cached input tokens",
                    "output tokens"
                ],
        "Unexpected credit rate columns"
    );
    let suffix = Regex::new(r"\s*\\?\*$")?;
    let modality = Regex::new(r" \((?:image|text|audio|video)\)$")?;
    let model = Regex::new(r"^[a-z0-9]+(?:[.-][a-z0-9]+)*$")?;
    let price = Regex::new(r"^((?:[0-9]+|[0-9]{1,3}(?:,[0-9]{3})+)(?:\.[0-9]+)?) credits?$")?;
    let mut result = json!({});
    for row in rows.iter().skip(1) {
        ensure!(row.len() == 4, "Invalid credit rate row");
        let name = suffix.replace(&row[0], "").replace('\u{2011}', "-");
        if modality.is_match(&name) {
            continue;
        }
        let key = name.replace(' ', "-");
        ensure!(
            model.is_match(&key) && result.get(&key).is_none(),
            "Invalid or duplicate credit rate model"
        );
        let mut rates = Vec::new();
        for col in &row[1..] {
            let m = price.captures(col).context("Invalid credit rate or unit")?;
            rates.push(positive(&m[1])?);
        }
        result[key] = json!(rates);
    }
    ensure!(
        !result.as_object().unwrap().is_empty(),
        "Credit rate table contains no text models"
    );
    Ok(result)
}

fn fresh(cache: &Value, limit: i64) -> bool {
    cache["fetched_at"]
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .is_some_and(|stamp| (0..limit).contains(&(Utc::now().timestamp() - stamp.timestamp())))
}

fn downloaded(c: &Connection, cache: &Value) -> Result<Value> {
    let data: Value = serde_json::from_str(&fetch(c, MODELS_URL, 16_000_000, 20)?)?;
    let rows = data["openai"]["models"]
        .as_object()
        .context("价格目录缺少 OpenAI 模型表")?;
    let mut merged = cache["catalog"]["openai"]["models"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut valid = false;
    for (name, row) in rows {
        if parse_model(name, &data).is_ok() {
            valid = true;
            merged.insert(name.clone(), row.clone());
        }
    }
    if !valid {
        bail!("价格目录没有有效的 OpenAI 单价，保留上次有效缓存");
    }
    Ok(json!({"openai":{"models":merged}}))
}

pub fn refresh(c: &mut Connection, _tz: &str, force: bool) -> Result<Value> {
    // Only serialize refreshes within the process. No SQLite write lock is
    // held while network requests are in flight.
    static REFRESH: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _lock = REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cached(c, CATALOG_KEY)?;
    let cat = Catalog::load(c)?;
    let prices_current = !force
        && fresh(&cache, 86400)
        && cat
            .seen
            .iter()
            .all(|m| parse_model(m, &cache["catalog"]).is_ok());
    if prices_current
        && fresh(&cat.speed, 86400)
        && fresh(&cat.credits, 86400)
        && cat
            .seen
            .iter()
            .all(|m| cat.rates.rates.contains_key(&credit_model(m)))
    {
        return Ok(Value::Null);
    }
    let stamp = now();
    {
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !force {
            if let Some(last) = metadata(&tx, "models_dev_last_attempt")? {
                if fresh(&json!({"fetched_at":last}), 900) {
                    return Ok(Value::Null);
                }
            }
        }
        store::put(&tx, "models_dev_last_attempt", &stamp)?;
        if !prices_current {
            store::prepare(&tx, false)?;
        }
        tx.commit()?;
    }
    let mut updated = Vec::new();
    let mut failed = json!({});
    let mut unavailable = Vec::new();
    let mut payload = cat.base.clone();
    let mut remote = None;
    if !prices_current {
        match downloaded(c, &cache) {
            Ok(models) => {
                let mut names = cat.seen.clone();
                names.extend(payload["models"].as_object().unwrap().keys().cloned());
                for name in names {
                    if name == store::AUTO_REVIEW || !store::valid_name(&name) {
                        continue;
                    }
                    if models["openai"]["models"].get(&name).is_none() {
                        unavailable.push(name);
                        continue;
                    }
                    match parse_model(&name, &models) {
                        Ok(parsed) => {
                            store::apply(&mut payload, &name, parsed, &json!(stamp));
                            updated.push(name);
                        }
                        Err(err) => failed[name] = json!(err.to_string()),
                    }
                }
                remote = Some(models);
            }
            Err(err) => failed["models.dev"] = json!(err.to_string()),
        }
    }
    let mut speed = None;
    let mut tokens = None;
    match fetch(c, SPEED_URL, 1_000_000, 10) {
        Ok(doc) => {
            match speed_table(&doc) {
                Ok(models) => {
                    speed =
                        Some(json!({"source_url":SPEED_SOURCE,"models":models,"fetched_at":stamp}))
                }
                Err(err) => failed["ChatGPT Learn"] = json!(err.to_string()),
            }
            match token_table(&doc) {
                Ok(models) => {
                    let mut merged = cat.credits["models"]
                        .as_object()
                        .cloned()
                        .unwrap_or_default();
                    merged.extend(models.as_object().unwrap().clone());
                    tokens =
                        Some(json!({"source_url":TOKEN_SOURCE,"models":merged,"fetched_at":stamp}));
                }
                Err(err) => failed["ChatGPT Learn (credits)"] = json!(err.to_string()),
            }
        }
        Err(err) => failed["ChatGPT Learn"] = json!(err.to_string()),
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(table) = &speed {
        store::put(&tx, SPEED_KEY, &table.to_string())?;
    }
    if let Some(table) = &tokens {
        store::put(&tx, CREDIT_KEY, &table.to_string())?;
    }
    let mut fetched = if prices_current {
        cache["fetched_at"].clone()
    } else {
        cat.status["fetched_at"].clone()
    };
    if !prices_current {
        store::prepare(&tx, false)?;
        if let Some(remote) = remote {
            store::put(
                &tx,
                CATALOG_KEY,
                &json!({"fetched_at":stamp,"catalog":remote}).to_string(),
            )?;
        }
        let mut source = cat.status["source"].as_str().unwrap_or("bundled");
        if !updated.is_empty() {
            payload["as_of"] = json!(&stamp[..10]);
            fetched = json!(stamp);
            source = "models_dev";
        }
        let errors = failed
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| format!("{k}: {}", v.as_str().unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("; ");
        tx.execute("UPDATE pricing_catalog SET payload_json=?, source=?, fetched_at=?,refresh_attempted_at=?,refresh_error=? WHERE singleton=1",
            params![payload.to_string(),source,fetched.as_str(),stamp,(!errors.is_empty()).then_some(errors)])?;
        store::prepare(&tx, false)?;
    }
    tx.commit()?;
    Ok(
        json!({"updated_models":updated,"failed_models":failed,"unavailable_models":unavailable,"fetched_at":fetched,
        "speed_multipliers_updated":speed.is_some(),"credit_rates_updated":tokens.is_some()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_schedule_and_separate_token_tables() -> Result<()> {
        let doc = r"## Speed multipliers
Fast
| Model | Included usage | Credits / PAYG |
| --- | --- | --- |
| GPT-6.1 Sol<br />GPT-6.1 Terra | 2.5x | 2x |
Ultrafast
| Model | Included usage | Credits / PAYG |
| --- | --- | --- |
| GPT-6.1 Sol<br />GPT-6.1 Terra | 6x | 3x\* / 6x |
\* For GPT-6.1 Sol and GPT-6.1 Terra, credits cost 6x starting March 1, 2027 (Pacific time).
## Token rates
| Credits per 1M tokens | Input Tokens | Cached Input Tokens | Output tokens |
| --- | :---: | --- | --- |
| GPT‑6.1 Sol | 10 credits | 1 credit | 100 credits |
";
        let rates = speed_table(doc)?;
        assert_eq!(rates["gpt-6.1-terra"]["fast"]["included_usage"], 2.5);
        assert_eq!(
            rates["gpt-6.1-sol"]["ultrafast"]["credits_change"]["effective_at"],
            "2027-03-01T08:00:00+00:00"
        );
        let broken = doc.replace("March 1, 2027", "not known");
        assert!(speed_table(&broken).is_err());
        assert_eq!(token_table(&broken)?["gpt-6.1-sol"], json!([10., 1., 100.]));
        assert!(speed_table(&doc.replace("2.5x", "0x")).is_err());
        Ok(())
    }

    #[test]
    fn html_tables_reject_bad_or_partial_rows() -> Result<()> {
        let doc = "## Token rates
<table><thead><tr><th scope=\"col\">Credits per 1M tokens</th><th>Input Tokens</th>
<th>Cached input tokens</th><th>Output Tokens</th></tr></thead>
<tbody><tr><td>Future&nbsp;Model *</td><td>200 credits</td><td>10 credits</td><td>1,000 credits</td></tr>
<tr><td>GPT-Image-2 (text)</td><td>10 credits</td><td>1 credit</td><td>30 credits</td></tr></tbody>
<tfoot><tr><td>These are notes</td></tr></tfoot></table>
## More
<table><tr><td>Ignored</td></tr></table>";
        assert_eq!(token_table(doc)?, json!({"future-model":[200.,10.,1000.]}));
        for invalid in [
            "10,00 credits",
            "NaN credits",
            "0 credits",
            "1,000",
            "1,000 USD",
        ] {
            assert!(token_table(&doc.replace("1,000 credits", invalid)).is_err());
        }
        assert!(token_table(&doc.replace("</table>", "")).is_err());
        assert!(token_table(&doc.replace("<td>10 credits</td>", "")).is_err());
        Ok(())
    }

    #[test]
    fn exact_provider_and_context_prices() -> Result<()> {
        let doc = json!({
            "openai":{"models":{"future":{"cost":{"input":"3","output":20,
                "context_over_200k":{"input":5},
                "tiers":[{"tier":{"type":"context","size":250000},"input":6,"output":30}]}}}},
            "other":{"models":{"missing":{"cost":{"input":1,"output":5}}}}
        });
        let price = parse_model("future", &doc)?;
        assert_eq!(price["context_threshold"], 250000);
        assert_eq!(price["api_usd_long_context"]["input"], 6.);
        assert!(price["api_usd"]["cache_write"].is_null());
        assert!(parse_model("missing", &doc).is_err());
        for invalid in [json!(true), json!("-1"), json!("NaN"), json!("inf")] {
            assert!(num(&invalid).is_err());
        }
        Ok(())
    }
}
