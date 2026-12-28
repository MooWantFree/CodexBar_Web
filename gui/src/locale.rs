use crate::model::txt;
use serde_json::Value;
use std::collections::HashMap;

pub struct Labels {
    lang: String,
    messages: HashMap<String, String>,
    errors: Value,
}
macro_rules! locale {
    ($lang:literal, $($name:literal),+) => { [$(($name, include_str!(concat!("../../frontend/src/locales/",$lang,"/",$name,".json")))),+] }
}
macro_rules! dictionaries {
    ($lang:literal) => {
        locale!(
            $lang, "common", "usage", "settings", "pricing", "dates", "quota", "costs", "system"
        )
    };
}

impl Labels {
    pub fn new(choice: &str) -> Self {
        let preferred = if choice.is_empty() {
            sys_locale::get_locale().unwrap_or_default()
        } else {
            choice.into()
        };
        let lang = preferred.split(['-', '_']).next().unwrap_or_default();
        let sources = match lang {
            "zh" => dictionaries!("zh"),
            "ja" => dictionaries!("ja"),
            _ => dictionaries!("en"),
        };
        let mut messages = HashMap::new();
        for (ns, source) in sources {
            let values: HashMap<String, String> =
                serde_json::from_str(source).expect("invalid translation");
            for (key, value) in values {
                messages.insert(format!("{ns}:{key}"), value.clone());
                messages.entry(key).or_insert(value);
            }
        }
        let mut out = Self {
            lang: lang.to_owned(),
            messages,
            errors: serde_json::from_str(include_str!(
                "../../frontend/src/locales/backend-messages.json"
            ))
            .unwrap(),
        };
        for (k, zh, en, ja) in [
            ("auto", "跟随系统", "System", "システム"),
            ("appearance", "外观", "Appearance", "外観"),
            ("light", "浅色", "Light", "ライト"),
            ("dark", "深色", "Dark", "ダーク"),
            ("open", "打开主窗口", "Open report", "メイン画面"),
            ("closeToday", "收起概览", "Close overview", "概要を閉じる"),
            ("windowMinimize", "最小化", "Minimize", "最小化"),
            ("windowMaximize", "最大化", "Maximize", "最大化"),
            ("windowRestore", "还原", "Restore", "元に戻す"),
            ("windowClose", "关闭", "Close", "閉じる"),
            ("quotaLeft", "剩余额度", "Quota remaining", "残りの利用枠"),
            (
                "todayCalls",
                "{{count}} 次调用",
                "{{count}} calls",
                "{{count}} 回の呼び出し",
            ),
            (
                "todayCalls_one",
                "{{count}} 次调用",
                "{{count}} call",
                "{{count}} 回の呼び出し",
            ),
            ("quick", "今日概览", "Today at a glance", "今日の概要"),
            ("restart", "重新启动", "Restart", "再起動"),
            ("quit", "退出", "Quit", "終了"),
            ("edit", "编辑", "Edit", "編集"),
            ("saved", "已保存", "Saved", "保存しました"),
            ("custom", "自定义", "Custom", "カスタム"),
            (
                "dayStart",
                "一天开始时间",
                "Day starts at",
                "1 日の開始時刻",
            ),
            ("wholeDays", "整日", "Full days", "終日"),
            ("byMinute", "指定时间", "Set times", "時刻指定"),
            (
                "chooseEnd",
                "选择结束日期",
                "Select end date",
                "終了日を選択",
            ),
            (
                "sameDayHours",
                "{{start}} 至 {{end}} 计为一天",
                "One day runs from {{start}} to {{end}}",
                "{{start}} ～ {{end}} を 1 日として集計",
            ),
            (
                "nextDayHours",
                "{{start}} 至次日 {{end}} 计为一天",
                "{{start}} to {{end}} the next day",
                "{{start}} ～ 翌日 {{end}} を 1 日として集計",
            ),
            ("apply", "应用", "Apply", "適用"),
            ("cancel", "取消", "Cancel", "キャンセル"),
            ("copy", "复制表格", "Copy table", "表をコピー"),
            ("columns", "显示列", "Columns", "表示列"),
            ("autoWidth", "自动列宽", "Auto width", "列幅を自動調整"),
            ("tableAmount", "用量等价", "USD equiv.", "ドル換算"),
            ("chart5h", "5 小时", "5h", "5 時間"),
            ("chart24h", "24 小时", "24h", "24 時間"),
            ("chart7d", "7 天", "7d", "7 日"),
            ("chart28d", "28 天", "28d", "28 日"),
            (
                "historyOverview",
                "历史总览",
                "History overview",
                "履歴の概要",
            ),
            (
                "historyPanHint",
                "拖至边缘连续移动，点击细时间线跨月跳转",
                "Drag to an edge to scroll, or click the thin bar to jump",
                "端までドラッグしてスクロール、下のバーをクリックして移動",
            ),
            (
                "timeRangeEmpty",
                "该时段暂无读数",
                "No readings in this range",
                "この期間には記録がありません",
            ),
            (
                "historyMoveHint",
                "拖动蓝框平移，拖动主图微调",
                "Drag the selection to move or the main chart for finer control",
                "青枠をドラッグして移動、上のグラフで微調整",
            ),
            (
                "moreResets",
                "更多重置时间见下方记录",
                "More reset times below",
                "他のリセット時刻は下の履歴にあります",
            ),
            (
                "includedFastFee",
                "含 Fast 加价 {{amount}}",
                "Incl. {{amount}} Fast fee",
                "うち Fast 加算 {{amount}}",
            ),
            (
                "weightedCreditNote",
                "按本账号的模型权重折算为等价 credit。购买 credit 的实付金额以订单为准。",
                "Equivalent credits use this account’s model weights. Check your order for the actual purchase price.",
                "このアカウントのモデル別の重みで credit に換算します。実際の購入金額は注文内容をご確認ください。",
            ),
            (
                "fullCreditFormula",
                "100% 估算 = 观测期间的加权 credit ÷ 同期已用额度增加的百分点 × 100。",
                "100% estimate = weighted credits used ÷ percentage points consumed over the same period × 100.",
                "100% 推計 = 観測期間の加重 credit ÷ 同期間の使用率の増分（ポイント）× 100。",
            ),
            (
                "fullUsdFormula",
                "100% 估算 = 本周期已用的等价金额 ÷ 已消耗的额度百分点 × 100。",
                "100% estimate = equivalent USD used this cycle ÷ quota percentage points consumed × 100.",
                "100% 推計 = 今期のドル換算額 ÷ 使用済みの枠（パーセントポイント）× 100。",
            ),
            (
                "partialCost",
                "部分调用计价不完整",
                "Incomplete pricing for some calls",
                "一部の呼び出しは料金が未確定です",
            ),
            ("copied", "已复制", "Copied", "コピーしました"),
            ("offline", "离线", "Offline", "オフライン"),
            (
                "offlineQuota",
                "离线模式已启用，显示本地保存的额度历史。",
                "Offline mode. Showing locally saved quota history.",
                "オフラインのため、保存済みの上限履歴を表示しています。",
            ),
            (
                "fastQuota",
                "Fast · 订阅额度",
                "Fast · included usage",
                "Fast · サブスク枠",
            ),
            (
                "ultraQuota",
                "Ultrafast · 订阅额度",
                "Ultrafast · included usage",
                "Ultrafast · サブスク枠",
            ),
            ("liveLocal", "本地日志", "Local logs", "ローカルログ"),
            ("details", "查看明细", "Details", "詳細"),
            ("expand", "展开详情", "Expand", "拡大"),
            ("split", "分栏", "Split", "分割"),
            ("cutoff", "截至", "Through", "更新"),
            ("search", "搜索", "Search", "検索"),
            ("pricingTab", "模型定价", "Pricing", "モデル料金"),
            ("resetCards", "重置卡", "Reset credits", "リセットカード"),
            ("more", "更多", "More", "その他"),
            ("ready", "已就绪", "Ready", "準備完了"),
            ("exact", "精确区间", "Exact interval", "正確な範囲"),
            ("retry", "重试", "Retry", "再試行"),
            ("days", "天", "d", "日"),
            ("hours", "小时", "h", "時間"),
            ("min", "分", "min", "分"),
            ("now", "现在", "Now", "今"),
            (
                "localHistory",
                "本地历史记录",
                "Saved history",
                "保存済み履歴",
            ),
            ("precision", "时间范围", "Time range", "期間"),
            (
                "enabledTray",
                "关闭窗口后继续在托盘运行",
                "Keep running in the tray when closed",
                "閉じても常駐する",
            ),
        ] {
            out.messages.insert(
                k.into(),
                match lang {
                    "zh" => zh,
                    "ja" => ja,
                    _ => en,
                }
                .into(),
            );
        }
        out
    }
    pub fn activate(&self) {
        gpui_kit::component::set_locale(match self.lang.as_str() {
            "zh" => "zh-CN",
            "ja" => "ja",
            _ => "en",
        });
    }
    pub fn get(&self, key: &str) -> String {
        self.messages
            .get(key)
            .or_else(|| self.messages.get(&format!("{key}_other")))
            .cloned()
            .unwrap_or_else(|| key.into())
    }
    pub fn fill(&self, key: &str, fields: &[(&str, String)]) -> String {
        let mut text = if self.lang == "en" && fields.iter().any(|(k, v)| *k == "count" && v == "1")
        {
            self.messages
                .get(&format!("{key}_one"))
                .cloned()
                .unwrap_or_else(|| self.get(key))
        } else {
            self.get(key)
        };
        for (k, v) in fields {
            text = text
                .replace(&format!("{{{{{k}}}}}"), v)
                .replace(&format!("{{{{{k}, number}}}}"), v);
        }
        text
    }
    pub fn backend(&self, msg: &str) -> String {
        let msg = msg
            .split_once(':')
            .filter(|(code, _)| code.len() == 3 && code.parse::<u16>().is_ok())
            .map_or(msg, |(_, v)| v);
        if msg == "离线模式已启用，显示本地保存的额度历史。" {
            return self.get("offlineQuota");
        }
        self.errors["exact"][msg]
            .as_str()
            .map(|key| self.get(key))
            .unwrap_or_else(|| self.get(msg))
    }
    pub fn window_name(&self, item: &Value) -> String {
        let minutes = item["window_minutes"].as_f64().unwrap_or(0.) as i64;
        let name = match minutes {
            10080 => self.get("weeklyQuota"),
            0 => self.get(if item["slot"] == "primary" {
                "primaryQuotaWindow"
            } else {
                "secondaryQuotaWindow"
            }),
            v => {
                let (k, n) = if v % 1440 == 0 {
                    ("common:dayQuota", v / 1440)
                } else if v % 60 == 0 {
                    ("common:hourQuota", v / 60)
                } else {
                    ("common:minuteQuota", v)
                };
                self.fill(k, &[("count", n.to_string())])
            }
        };
        if item["limit_id"] != "codex" && !txt(&item["limit_name"]).is_empty() {
            format!("{} · {name}", txt(&item["limit_name"]))
        } else {
            name
        }
    }
}
