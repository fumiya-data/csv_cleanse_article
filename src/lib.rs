// このライブラリは、CSV の各セルを列ごとの規則で検査・正規化し、
// 「整形済み CSV」「問題一覧 CSV」「集計サマリー」の 3 つを一度に生成します。
// ファイルへ直接書き込まず String として返すため、CLI、Web API、テストのどこからでも利用できます。
//
// HashSet は顧客 ID の重複検出、fmt::Write はサマリー文字列の組み立て、
// NaiveDate と Decimal は日付・金額を文字列の見た目だけでなく値として検証するために使います。
use std::collections::HashSet;
use std::fmt::{self, Write};
use std::io;

use chrono::NaiveDate;
use rust_decimal::Decimal;

// cleanse_csv の成果物です。cleaned_csv は採用された行、issues_csv は修復・不正・
// スキップの明細、summary は処理件数と列別の状態件数を保持します。
pub struct CleanseOutput {
    pub cleaned_csv: String,
    pub issues_csv: String,
    pub summary: String,
}

// CSV の読み書き、内部 writer の I/O、バイト列から String への UTF-8 変換で起きる
// エラーを 1 つにまとめます。下の From 実装により、各処理では ? でそのまま伝播できます。
#[derive(Debug)]
pub enum CleanseError {
    Csv(csv::Error),
    Io(io::Error),
    Utf8(std::string::FromUtf8Error),
}

// 呼び出し側がエラーの種類を判別しやすいよう、原因の分類名を付けて表示します。
impl fmt::Display for CleanseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CleanseError::Csv(error) => write!(f, "CSV error: {error}"),
            CleanseError::Io(error) => write!(f, "I/O error: {error}"),
            CleanseError::Utf8(error) => write!(f, "UTF-8 error: {error}"),
        }
    }
}

impl std::error::Error for CleanseError {}

// 外部ライブラリ由来のエラーを CleanseError へ変換する 3 つの実装です。
impl From<csv::Error> for CleanseError {
    fn from(error: csv::Error) -> Self {
        CleanseError::Csv(error)
    }
}

impl From<io::Error> for CleanseError {
    fn from(error: io::Error) -> Self {
        CleanseError::Io(error)
    }
}

impl From<std::string::FromUtf8Error> for CleanseError {
    fn from(error: std::string::FromUtf8Error) -> Self {
        CleanseError::Utf8(error)
    }
}

// 入力 CSV の 8 列を型として表します。ALL、index、header を同じ型に集約することで、
// 列順・配列位置・ヘッダー名が処理ごとに食い違うのを防ぎます。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Column {
    CustomerId,
    FullName,
    Email,
    Phone,
    Country,
    SignupDate,
    TotalSpend,
    IsSubscribed,
}

impl Column {
    pub const ALL: [Column; 8] = [
        Column::CustomerId,
        Column::FullName,
        Column::Email,
        Column::Phone,
        Column::Country,
        Column::SignupDate,
        Column::TotalSpend,
        Column::IsSubscribed,
    ];

    pub fn index(self) -> usize {
        match self {
            Column::CustomerId => 0,
            Column::FullName => 1,
            Column::Email => 2,
            Column::Phone => 3,
            Column::Country => 4,
            Column::SignupDate => 5,
            Column::TotalSpend => 6,
            Column::IsSubscribed => 7,
        }
    }

    pub fn header(self) -> &'static str {
        match self {
            Column::CustomerId => "customer_id",
            Column::FullName => "full_name",
            Column::Email => "email",
            Column::Phone => "phone",
            Column::Country => "country",
            Column::SignupDate => "signup_date",
            Column::TotalSpend => "total_spend",
            Column::IsSubscribed => "is_subscribed",
        }
    }
}

// 1 列分のスキーマです。required は空欄や不正値で行全体を捨てるかを表し、
// normalize はその列専用の検査関数を指します。
pub struct ColumnRule {
    pub column: Column,
    pub required: bool,
    pub normalize: fn(&str) -> FieldResult,
}

// customer_id と full_name だけを必須とし、残りは任意列として処理します。
// 任意列が不正でも行は残り、そのセルは空文字になって issues.csv に理由が記録されます。
pub const SCHEMA: &[ColumnRule] = &[
    ColumnRule {
        column: Column::CustomerId,
        required: true,
        normalize: columns::customer_id::process,
    },
    ColumnRule {
        column: Column::FullName,
        required: true,
        normalize: columns::full_name::process,
    },
    ColumnRule {
        column: Column::Email,
        required: false,
        normalize: columns::email::process,
    },
    ColumnRule {
        column: Column::Phone,
        required: false,
        normalize: columns::phone::process,
    },
    ColumnRule {
        column: Column::Country,
        required: false,
        normalize: columns::country::process,
    },
    ColumnRule {
        column: Column::SignupDate,
        required: false,
        normalize: columns::signup_date::process,
    },
    ColumnRule {
        column: Column::TotalSpend,
        required: false,
        normalize: columns::total_spend::process,
    },
    ColumnRule {
        column: Column::IsSubscribed,
        required: false,
        normalize: columns::is_subscribed::process,
    },
];

// セルの処理結果を 4 状態に分類します。Clean は変更なし、Repaired は利用可能な形へ修復、
// Empty は任意列なら許容される空欄、Invalid は出力値として採用できない状態です。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldDisposition {
    Clean,
    Repaired,
    Empty,
    Invalid,
}

impl FieldDisposition {
    fn as_str(self) -> &'static str {
        match self {
            FieldDisposition::Clean => "clean",
            FieldDisposition::Repaired => "repaired",
            FieldDisposition::Empty => "empty",
            FieldDisposition::Invalid => "invalid",
        }
    }
}

// 正規化後の値と状態、理由を一組で持ちます。cleaned が None の Empty/Invalid は、
// cleaned.csv へ書く際に output_value によって空文字へ変換されます。
#[derive(Debug, Clone)]
pub struct FieldResult {
    pub cleaned: Option<String>,
    pub disposition: FieldDisposition,
    pub reason: Option<String>,
}

// 各状態の生成方法をコンストラクタに閉じ込め、cleaned・disposition・reason の
// 組み合わせが矛盾しないようにします。
impl FieldResult {
    pub fn clean(value: impl Into<String>) -> Self {
        Self {
            cleaned: Some(value.into()),
            disposition: FieldDisposition::Clean,
            reason: None,
        }
    }

    pub fn repaired(value: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            cleaned: Some(value.into()),
            disposition: FieldDisposition::Repaired,
            reason: Some(reason.into()),
        }
    }

    pub fn empty() -> Self {
        Self {
            cleaned: None,
            disposition: FieldDisposition::Empty,
            reason: None,
        }
    }

    pub fn invalid(reason: impl Into<String>) -> Self {
        Self {
            cleaned: None,
            disposition: FieldDisposition::Invalid,
            reason: Some(reason.into()),
        }
    }

    pub fn output_value(&self) -> String {
        self.cleaned.clone().unwrap_or_default()
    }
}

// cleaned.csv に実際に採用された行について、列ごとの 4 状態を集計します。
#[derive(Default, Clone)]
struct FieldCounts {
    clean: usize,
    repaired: usize,
    empty: usize,
    invalid: usize,
}

impl FieldCounts {
    fn count(&mut self, disposition: FieldDisposition) {
        match disposition {
            FieldDisposition::Clean => self.clean += 1,
            FieldDisposition::Repaired => self.repaired += 1,
            FieldDisposition::Empty => self.empty += 1,
            FieldDisposition::Invalid => self.invalid += 1,
        }
    }
}

// issues.csv の 1 レコードです。セル単位・行単位・CSV パーサー単位の問題を
// 共通形式で保持し、元値、修復値、処置、理由を追跡できるようにします。
struct Issue {
    line_number: u64,
    issue_type: &'static str,
    column: String,
    raw_value: String,
    cleaned_value: String,
    disposition: String,
    reason: String,
}

// 1 回の実行中に問題明細と各種カウンタを蓄積する内部レポートです。
// 行の採否とセルの状態を別々に数えるため、スキップ理由と品質傾向の両方を確認できます。
struct Report {
    run_id: String,
    issues: Vec<Issue>,
    field_counts: Vec<FieldCounts>,
    records_seen: u64,
    rows_written: u64,
    rows_skipped: u64,
    parser_errors: u64,
    embedded_headers: u64,
    duplicate_rows: u64,
    required_field_failures: u64,
    rows_with_repairs: u64,
    rows_with_invalid_fields: u64,
}

impl Report {
    // 列数と同じ数の FieldCounts を用意し、すべてのカウンタを 0 から開始します。
    fn new(run_id: impl Into<String>) -> Self {
        Self {
            run_id: run_id.into(),
            issues: Vec::new(),
            field_counts: vec![FieldCounts::default(); Column::ALL.len()],
            records_seen: 0,
            rows_written: 0,
            rows_skipped: 0,
            parser_errors: 0,
            embedded_headers: 0,
            duplicate_rows: 0,
            required_field_failures: 0,
            rows_with_repairs: 0,
            rows_with_invalid_fields: 0,
        }
    }

    // 採用行のセル状態を列別に加算します。正常値と単なる空欄は件数だけを数え、
    // 修復値と不正値は原因を追えるよう Issue としても保存します。
    fn record_field_result(
        &mut self,
        line_number: u64,
        column: Column,
        raw: &str,
        result: &FieldResult,
    ) {
        self.field_counts[column.index()].count(result.disposition);

        if matches!(
            result.disposition,
            FieldDisposition::Repaired | FieldDisposition::Invalid
        ) {
            self.issues.push(Issue {
                line_number,
                issue_type: "field",
                column: column.header().to_string(),
                raw_value: raw.to_string(),
                cleaned_value: result.output_value(),
                disposition: result.disposition.as_str().to_string(),
                reason: result.reason.clone().unwrap_or_default(),
            });
        }
    }

    // 埋め込みヘッダー、必須列エラー、重複、列入れ替えなど、行全体に関係する問題を記録します。
    fn record_row_issue(
        &mut self,
        line_number: u64,
        column: impl Into<String>,
        raw_value: impl Into<String>,
        cleaned_value: impl Into<String>,
        disposition: impl Into<String>,
        reason: impl Into<String>,
    ) {
        self.issues.push(Issue {
            line_number,
            issue_type: "row",
            column: column.into(),
            raw_value: raw_value.into(),
            cleaned_value: cleaned_value.into(),
            disposition: disposition.into(),
            reason: reason.into(),
        });
    }

    // CSV 構文自体を読めなかった場合はセル情報を取得できないため、行番号とエラー理由を記録します。
    fn record_parser_error(&mut self, line_number: u64, reason: impl Into<String>) {
        self.parser_errors += 1;
        self.issues.push(Issue {
            line_number,
            issue_type: "parser",
            column: String::new(),
            raw_value: String::new(),
            cleaned_value: String::new(),
            disposition: "invalid".to_string(),
            reason: reason.into(),
        });
    }

    // 蓄積した Issue を、実行 ID 付きの CSV へ直列化します。
    // csv::Writer を使うので、値にカンマや改行が含まれても適切にエスケープされます。
    fn issues_csv(&self) -> Result<String, CleanseError> {
        let mut writer = csv::Writer::from_writer(Vec::new());
        writer.write_record([
            "run_id",
            "line_number",
            "issue_type",
            "column",
            "raw_value",
            "cleaned_value",
            "disposition",
            "reason",
        ])?;

        for issue in &self.issues {
            let line_number = issue.line_number.to_string();
            writer.write_record([
                self.run_id.as_str(),
                line_number.as_str(),
                issue.issue_type,
                issue.column.as_str(),
                issue.raw_value.as_str(),
                issue.cleaned_value.as_str(),
                issue.disposition.as_str(),
                issue.reason.as_str(),
            ])?;
        }

        writer_to_string(writer)
    }

    // 行単位の採用・スキップ内訳と、採用行に含まれる列別状態を人間向けテキストに整形します。
    fn summary(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "run_id: {}", self.run_id);
        let _ = writeln!(out);
        let _ = writeln!(out, "records_seen:              {}", self.records_seen);
        let _ = writeln!(out, "rows_written:              {}", self.rows_written);
        let _ = writeln!(out, "rows_skipped:              {}", self.rows_skipped);
        let _ = writeln!(out, "parser_errors:             {}", self.parser_errors);
        let _ = writeln!(out, "embedded_headers:          {}", self.embedded_headers);
        let _ = writeln!(out, "duplicate_rows:            {}", self.duplicate_rows);
        let _ = writeln!(
            out,
            "required_field_failures:   {}",
            self.required_field_failures
        );
        let _ = writeln!(out, "rows_with_repairs:         {}", self.rows_with_repairs);
        let _ = writeln!(
            out,
            "rows_with_invalid_fields:  {}",
            self.rows_with_invalid_fields
        );
        let _ = writeln!(out);
        let _ = writeln!(out, "field results for rows_written:");

        for column in Column::ALL {
            let counts = &self.field_counts[column.index()];
            let _ = writeln!(
                out,
                "  {:<16} clean={} repaired={} empty={} invalid={}",
                column.header(),
                counts.clean,
                counts.repaired,
                counts.empty,
                counts.invalid
            );
        }

        out
    }
}

// 正規化前の値も残しておく中間表現です。FieldResult だけでなく raw を保持することで、
// 後から issues.csv に「何がどう変わったか」を記録できます。
struct FieldOutcome {
    column: Column,
    raw: String,
    result: FieldResult,
}

// CSV クレンジング全体の入口です。
// 1. CSV を行単位で読む
// 2. 埋め込みヘッダーと email/phone の入れ替わりを検出する
// 3. SCHEMA に従って全セルを正規化する
// 4. 必須列不備と customer_id 重複を除外する
// 5. 採用行、問題明細、集計をそれぞれ文字列へ変換する
// という順序で処理します。
pub fn cleanse_csv(input: &str, run_id: &str) -> Result<CleanseOutput, CleanseError> {
    // flexible(true) により列不足・列超過の行も読み取り、列単位の規則で判断できるようにします。
    // 出力 writer もメモリ上に置き、最後に UTF-8 の String として取り出します。
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .from_reader(input.as_bytes());

    let mut cleaned_writer = csv::Writer::from_writer(Vec::new());
    cleaned_writer.write_record(Column::ALL.iter().map(|column| column.header()))?;

    let mut report = Report::new(run_id);
    let mut duplicate_checker = DuplicateChecker::new();

    // 各レコードは成功・失敗を個別に扱います。1 行のパース失敗で処理全体を止めず、
    // エラーを issues.csv に残して次の行へ進みます。
    for record_result in reader.records() {
        match record_result {
            Ok(record) => {
                report.records_seen += 1;
                let line_number = record
                    .position()
                    .map(|position| position.line())
                    .unwrap_or(report.records_seen + 1);

                let mut fields = record.iter().map(str::to_string).collect::<Vec<_>>();

                // データ途中に再登場したヘッダーはデータとして正規化せず、行単位のスキップとして記録します。
                if is_header_row(&fields) {
                    report.rows_skipped += 1;
                    report.embedded_headers += 1;
                    report.record_row_issue(
                        line_number,
                        "",
                        "",
                        "",
                        "skipped",
                        "embedded header row inside the dataset",
                    );
                    continue;
                }

                // 列の値を使う前に、email と phone が双方の形式に見える場合だけ安全に入れ替えます。
                // その後、全列を同じ SCHEMA から正規化して FieldOutcome の配列を作ります。
                let contact_swap_reason = repair_contact_swap(&mut fields);
                let outcomes = normalize_fields(&fields);

                // 必須列の最初の不正を行の代表理由として記録し、この行は出力対象から外します。
                if let Some(required_failure) = first_required_failure(&outcomes) {
                    report.rows_skipped += 1;
                    report.required_field_failures += 1;
                    report.record_row_issue(
                        line_number,
                        required_failure.column.header(),
                        required_failure.raw.as_str(),
                        required_failure.result.output_value(),
                        "skipped",
                        required_failure
                            .result
                            .reason
                            .clone()
                            .unwrap_or_else(|| "required field is invalid".to_string()),
                    );
                    continue;
                }

                let customer_id = outcomes
                    .iter()
                    .find(|outcome| outcome.column == Column::CustomerId)
                    .and_then(|outcome| outcome.result.cleaned.as_deref())
                    .unwrap_or("");

                // 重複判定には空白除去などが済んだ customer_id を使います。
                // これにより、見た目の空白違いで同じ ID が別人として通過するのを防ぎます。
                if duplicate_checker.check(customer_id) {
                    report.rows_skipped += 1;
                    report.duplicate_rows += 1;
                    report.record_row_issue(
                        line_number,
                        Column::CustomerId.header(),
                        customer_id,
                        customer_id,
                        "skipped",
                        "duplicate customer_id",
                    );
                    continue;
                }

                if let Some(reason) = &contact_swap_reason {
                    report.record_row_issue(line_number, "", "", "", "repaired", reason);
                }

                let mut output_row = Vec::with_capacity(Column::ALL.len());
                let mut row_has_repair = contact_swap_reason.is_some();
                let mut row_has_invalid_field = false;

                // 採用する行だけを列別集計へ加えます。任意列の Invalid は空文字で出力し、
                // 行自体は残したうえで問題明細と rows_with_invalid_fields に反映します。
                for outcome in &outcomes {
                    report.record_field_result(
                        line_number,
                        outcome.column,
                        outcome.raw.as_str(),
                        &outcome.result,
                    );
                    output_row.push(outcome.result.output_value());
                    row_has_repair |= outcome.result.disposition == FieldDisposition::Repaired;
                    row_has_invalid_field |=
                        outcome.result.disposition == FieldDisposition::Invalid;
                }

                cleaned_writer.write_record(output_row)?;
                report.rows_written += 1;

                if row_has_repair {
                    report.rows_with_repairs += 1;
                }
                if row_has_invalid_field {
                    report.rows_with_invalid_fields += 1;
                }
            }
            // パース不能な行は位置情報から行番号を取得し、parser 種別の Issue に変換します。
            Err(error) => {
                let line_number = error
                    .position()
                    .map(|position| position.line())
                    .unwrap_or(report.records_seen + 1);
                report.record_parser_error(line_number, error.to_string());
            }
        }
    }

    // writer のバイト列を確定させ、3 種類の成果物を呼び出し側へまとめて返します。
    Ok(CleanseOutput {
        cleaned_csv: writer_to_string(cleaned_writer)?,
        issues_csv: report.issues_csv()?,
        summary: report.summary(),
    })
}

// SCHEMA を 1 回走査して、入力行を常に正式な 8 列分の FieldOutcome へ変換します。
// セルが足りない場合は空欄として扱い、必須列の Empty だけを Invalid へ格上げします。
fn normalize_fields(fields: &[String]) -> Vec<FieldOutcome> {
    SCHEMA
        .iter()
        .map(|rule| {
            let raw = fields
                .get(rule.column.index())
                .map(String::as_str)
                .unwrap_or("");
            let mut result = (rule.normalize)(raw);

            if rule.required && result.disposition == FieldDisposition::Empty {
                result = FieldResult::invalid("required field is missing");
            }

            FieldOutcome {
                column: rule.column,
                raw: raw.to_string(),
                result,
            }
        })
        .collect()
}

// 正規化済み結果から「必須かつ Invalid」の最初の列を探し、行スキップの理由に使います。
fn first_required_failure(outcomes: &[FieldOutcome]) -> Option<&FieldOutcome> {
    outcomes.iter().find(|outcome| {
        SCHEMA.iter().any(|rule| {
            rule.column == outcome.column
                && rule.required
                && outcome.result.disposition == FieldDisposition::Invalid
        })
    })
}

// csv::Writer を flush して内部バイト列を取り出し、UTF-8 String へ安全に変換します。
fn writer_to_string(mut writer: csv::Writer<Vec<u8>>) -> Result<String, CleanseError> {
    writer.flush()?;
    let bytes = writer
        .into_inner()
        .map_err(|error| CleanseError::Io(error.into_error()))?;
    Ok(String::from_utf8(bytes)?)
}

// 表記ゆれを正規化したうえで 8 列中 7 列以上が正式名と一致すれば、
// データ途中へ混入したヘッダーとみなします。1 列の軽微な崩れも許容する判定です。
fn is_header_row(fields: &[String]) -> bool {
    let matched = Column::ALL
        .iter()
        .filter(|column| {
            fields
                .get(column.index())
                .map(|value| normalize_header(value) == column.header())
                .unwrap_or(false)
        })
        .count();

    matched >= Column::ALL.len() - 1
}

// ヘッダー比較専用の正規化です。前後空白を除き、空白・ハイフンを _ に寄せ、英字を小文字化します。
fn normalize_header(value: &str) -> String {
    value
        .trim()
        .chars()
        .map(|c| {
            if c == ' ' || c == '-' {
                '_'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect()
}

// email 列が電話番号として妥当で、同時に phone 列がメールとして妥当な場合だけ値を交換します。
// 片方しか条件を満たさない曖昧なケースは、誤修復を避けるためそのままにします。
pub fn repair_contact_swap(fields: &mut [String]) -> Option<String> {
    let email_index = Column::Email.index();
    let phone_index = Column::Phone.index();

    let email_raw = fields.get(email_index)?.as_str();
    let phone_raw = fields.get(phone_index)?.as_str();

    let email_looks_phone = columns::phone::looks_like(email_raw);
    let phone_looks_email = columns::email::looks_like(phone_raw);

    if email_looks_phone && phone_looks_email {
        fields.swap(email_index, phone_index);
        Some("email and phone looked swapped".to_string())
    } else {
        None
    }
}

// 採用候補の customer_id を HashSet に保存し、insert が失敗したときだけ重複と判定します。
struct DuplicateChecker {
    seen_customer_ids: HashSet<String>,
}

impl DuplicateChecker {
    fn new() -> Self {
        Self {
            seen_customer_ids: HashSet::new(),
        }
    }

    fn check(&mut self, customer_id: &str) -> bool {
        !self.seen_customer_ids.insert(customer_id.to_string())
    }
}

// 列ごとの検査・正規化ロジックです。すべて同じ FieldResult を返すため、
// メイン処理は列固有の細部を知らずに、状態と理由だけを共通処理できます。
pub mod columns {

    use super::{Decimal, FieldResult, NaiveDate};

    // 前後空白を除去し、ASCII 英数字・ハイフン・アンダースコアだけを許可します。
    // 空欄はここでは Empty とし、必須判定は SCHEMA 側で一元的に行います。
    pub mod customer_id {

        use super::FieldResult;

        pub fn process(raw: &str) -> FieldResult {
            let trimmed = raw.trim();

            if trimmed.is_empty() {
                return FieldResult::empty();
            }

            let ok = trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');

            if !ok {
                return FieldResult::invalid("customer_id contains unsupported characters");
            }

            if trimmed != raw {
                FieldResult::repaired(trimmed, "trimmed surrounding whitespace")
            } else {
                FieldResult::clean(trimmed)
            }
        }
    }

    // 前後空白を除き、連続する各種空白を 1 個の半角スペースへまとめます。
    pub mod full_name {

        use super::FieldResult;

        pub fn process(raw: &str) -> FieldResult {
            let trimmed = raw.trim();

            if trimmed.is_empty() {
                return FieldResult::empty();
            }

            let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");

            if collapsed != raw {
                FieldResult::repaired(collapsed, "trimmed and collapsed whitespace")
            } else {
                FieldResult::clean(collapsed)
            }
        }
    }

    // 空白を除去後、@ が 1 個、ローカル部とドメインが非空、ドメインに . があることを確認します。
    // ローカル部の大小文字は保持し、比較上大小文字を区別しないドメイン部だけを小文字化します。
    pub mod email {

        use super::FieldResult;

        pub fn process(raw: &str) -> FieldResult {
            let compact: String = raw.trim().chars().filter(|c| !c.is_whitespace()).collect();

            if compact.is_empty() {
                return FieldResult::empty();
            }

            if compact.matches('@').count() != 1 {
                return FieldResult::invalid("email must contain exactly one @");
            }

            let (local, domain) = compact.split_once('@').expect("checked exactly one @");

            if local.is_empty() || domain.is_empty() {
                return FieldResult::invalid("email local part and domain must not be empty");
            }

            if !domain.contains('.') {
                return FieldResult::invalid("email domain must contain dot");
            }

            let normalized = format!("{}@{}", local, domain.to_ascii_lowercase());

            if normalized != raw {
                FieldResult::repaired(normalized, "removed whitespace and lowercased domain")
            } else {
                FieldResult::clean(normalized)
            }
        }

        pub fn looks_like(raw: &str) -> bool {
            process(raw).cleaned.is_some()
        }
    }

    // 先頭の +、ASCII/全角数字、一般的な区切り文字を受け付けます。
    // 数字は ASCII へ、区切りは除去し、国際電話番号の上限を踏まえ 7〜15 桁だけを有効にします。
    pub mod phone {

        use super::FieldResult;

        pub fn process(raw: &str) -> FieldResult {
            let trimmed = raw.trim();

            if trimmed.is_empty() {
                return FieldResult::empty();
            }

            let mut out = String::new();

            for c in trimmed.chars() {
                if c == '+' && out.is_empty() {
                    out.push(c);
                    continue;
                }

                if let Some(digit) = to_ascii_digit(c) {
                    out.push(digit);
                    continue;
                }

                if c.is_whitespace() || is_separator(c) {
                    continue;
                }

                return FieldResult::invalid(format!("phone contains unsupported character: {c}"));
            }

            let digits = out.strip_prefix('+').unwrap_or(&out);

            if digits.len() < 7 || digits.len() > 15 {
                return FieldResult::invalid("phone number must have 7 to 15 digits");
            }

            if out != trimmed {
                FieldResult::repaired(out, "normalized phone separators and digits")
            } else {
                FieldResult::clean(out)
            }
        }

        fn to_ascii_digit(c: char) -> Option<char> {
            match c {
                '0'..='9' => Some(c),
                '０'..='９' => {
                    let offset = c as u32 - '０' as u32;
                    char::from_u32('0' as u32 + offset)
                }
                _ => None,
            }
        }

        fn is_separator(c: char) -> bool {
            matches!(c, '-' | '(' | ')' | 'ー' | '−' | '‑' | '－')
        }

        pub fn looks_like(raw: &str) -> bool {
            process(raw).cleaned.is_some()
        }
    }

    // 複数の日付形式を実際の日付としてパースし、候補が 1 つに定まる場合だけ YYYY-MM-DD へ統一します。
    // どの形式にも合わない値と、月日を複数通りに解釈できる値は Invalid にします。
    pub mod signup_date {

        use super::{FieldResult, NaiveDate};

        const FORMATS: &[&str] = &["%Y-%m-%d", "%Y/%m/%d", "%Y.%m.%d", "%m/%d/%Y", "%d/%m/%Y"];

        pub fn process(raw: &str) -> FieldResult {
            let trimmed = raw.trim();

            if trimmed.is_empty() {
                return FieldResult::empty();
            }

            let mut candidates = Vec::new();

            for format in FORMATS {
                if let Ok(date) = NaiveDate::parse_from_str(trimmed, format) {
                    candidates.push(date);
                }
            }

            candidates.sort();
            candidates.dedup();

            match candidates.as_slice() {
                [] => FieldResult::invalid("date does not match supported formats"),
                [date] => {
                    let normalized = date.format("%Y-%m-%d").to_string();

                    if normalized != trimmed {
                        FieldResult::repaired(normalized, "normalized date format")
                    } else {
                        FieldResult::clean(normalized)
                    }
                }
                _ => FieldResult::invalid("date format is ambiguous"),
            }
        }
    }

    // 通貨記号と空白を除去し、カンマが正しい 3 桁区切りか、小数部が数字だけかを先に検証します。
    // その後 Decimal で値として読み取り、浮動小数点誤差を避けつつ負数を拒否します。
    pub mod total_spend {

        use super::{Decimal, FieldResult};

        pub fn process(raw: &str) -> FieldResult {
            let trimmed = raw.trim();

            if trimmed.is_empty() {
                return FieldResult::empty();
            }

            let candidate: String = trimmed
                .chars()
                .filter(|c| !matches!(*c, '¥' | '$' | '€') && !c.is_whitespace())
                .collect();

            if candidate.is_empty() {
                return FieldResult::invalid("total_spend has no numeric content");
            }

            let (integer_part, fractional_part) = match candidate.split_once('.') {
                Some((integer, fraction)) => (integer, Some(fraction)),
                None => (candidate.as_str(), None),
            };

            if let Some(fraction) = fractional_part {
                if fraction.is_empty() || !fraction.chars().all(|c| c.is_ascii_digit()) {
                    return FieldResult::invalid("total_spend has invalid decimal part");
                }
            }

            let unsigned_integer = integer_part.strip_prefix('-').unwrap_or(integer_part);

            if !valid_comma_grouping(unsigned_integer) {
                return FieldResult::invalid("total_spend has invalid comma grouping");
            }

            let normalized = candidate.replace(',', "");

            match normalized.parse::<Decimal>() {
                Ok(value) if value >= Decimal::ZERO => {
                    let output = value.to_string();

                    if output != trimmed {
                        FieldResult::repaired(
                            output,
                            "removed currency symbol, whitespace, or separators",
                        )
                    } else {
                        FieldResult::clean(output)
                    }
                }
                Ok(_) => FieldResult::invalid("total_spend must not be negative"),
                Err(_) => FieldResult::invalid("total_spend is not a decimal number"),
            }
        }

        fn valid_comma_grouping(integer: &str) -> bool {
            if integer.is_empty() {
                return false;
            }

            if !integer.contains(',') {
                return integer.chars().all(|c| c.is_ascii_digit());
            }

            let parts = integer.split(',').collect::<Vec<_>>();

            if parts[0].is_empty() || parts[0].len() > 3 {
                return false;
            }

            parts[0].chars().all(|c| c.is_ascii_digit())
                && parts[1..]
                    .iter()
                    .all(|part| part.len() == 3 && part.chars().all(|c| c.is_ascii_digit()))
        }
    }

    // true/false のほか、省略形、yes/no、1/0、日本語の「はい/いいえ」を受け付け、
    // 出力は必ず "true" または "false" に統一します。
    pub mod is_subscribed {

        use super::FieldResult;

        pub fn process(raw: &str) -> FieldResult {
            let trimmed = raw.trim();
            let normalized = trimmed.to_ascii_lowercase();

            if normalized.is_empty() {
                return FieldResult::empty();
            }

            match normalized.as_str() {
                "true" if trimmed == raw && trimmed == "true" => FieldResult::clean("true"),
                "false" if trimmed == raw && trimmed == "false" => FieldResult::clean("false"),
                "true" | "t" | "yes" | "y" | "1" => {
                    FieldResult::repaired("true", "normalized truthy value")
                }
                "false" | "f" | "no" | "n" | "0" => {
                    FieldResult::repaired("false", "normalized falsy value")
                }
                "はい" => FieldResult::repaired("true", "normalized Japanese truthy value"),
                "いいえ" => FieldResult::repaired("false", "normalized Japanese falsy value"),
                _ => FieldResult::invalid("boolean value is not recognized"),
            }
        }
    }

    // この例で対応する日本・米国・英国の国名と別名を、JP・US・GB の 2 文字コードへ統一します。
    // 別名表にない国は推測せず Invalid とします。
    pub mod country {

        use super::FieldResult;

        pub fn process(raw: &str) -> FieldResult {
            let trimmed = raw.trim();
            let normalized = trimmed.to_ascii_lowercase();

            if normalized.is_empty() {
                return FieldResult::empty();
            }

            let code = match normalized.as_str() {
                "jp" | "jpn" | "japan" | "日本" => "JP",
                "us" | "usa" | "united states" | "united states of america" => "US",
                "uk" | "gb" | "great britain" | "united kingdom" => "GB",
                _ => return FieldResult::invalid("country is not in alias table"),
            };

            if code != raw {
                FieldResult::repaired(code, "normalized country to code")
            } else {
                FieldResult::clean(code)
            }
        }
    }
}
