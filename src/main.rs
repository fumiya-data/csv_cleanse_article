// 実行ファイル側は、ライブラリが公開するクレンジング処理を呼び出し、
// 返された 3 種類の文字列を確認しやすい順番で画面へ表示します。
use csv_cleanse_article::cleanse_csv;

// 動作確認用の入力です。正常値だけでなく、空白や表記ゆれ、email/phone の入れ替わり、
// 途中に混ざったヘッダー、不正な任意列、必須列欠落、customer_id 重複を含めています。
// concat! はコンパイル時に各文字列を 1 つへ連結するため、実行時には通常の &str として扱えます。
const SAMPLE_CSV: &str = concat!(
    "customer_id,full_name,email,phone,country,signup_date,total_spend,is_subscribed\n",
    " C001 , Ada Lovelace , ADA@EXAMPLE.COM , ０９０-１２３４-５６７８ , Japan ,2024/03/01,\"¥12,300\",yes\n",
    "C002, Grace Hopper, 080-1111-2222, grace@example.com, JP,03/02/2024,\"$98.70\",TRUE\n",
    "customer_id,full_name,email,phone,country,signup_date,total_spend,is_subscribed\n",
    "C003, Alan Turing, alan.example.com, +44 20 7946 0958, United Kingdom,2024-13-01,\"12,34,56\",はい\n",
    "C004,  ,   , 12345, Wakanda,2024-04-01,\"free\",unknown\n",
    "C001, Ada L., ada@example.com, 09012345678, japan,2024-03-01,\"12300\",1\n",
    "C005,Michael J,mic@example.com,06012345678,US,2017-04-01,\"120\",true\n"
);

// エラーを Result で返す main にしているため、cleanse_csv が失敗した場合は ? で処理を中断し、
// Rust のランタイムへ原因をそのまま報告できます。成功時は生成物をファイルへ保存せず標準出力で確認します。
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // run_id は issues.csv と summary に入り、同じ入力を複数回処理した際の実行単位を識別します。
    let output = cleanse_csv(SAMPLE_CSV, "demo-run")?;

    // cleaned_csv は採用・正規化されたデータ、issues_csv は変更点や除外理由、
    // summary は全体件数と列別の品質状態です。print! を使い、各文字列が持つ改行をそのまま表示します。
    println!("=== cleaned.csv ===");

    print!("{}", output.cleaned_csv);

    println!("\n=== issues.csv ===");

    print!("{}", output.issues_csv);

    println!("\n=== summary ===");

    print!("{}", output.summary);

    Ok(())
}
