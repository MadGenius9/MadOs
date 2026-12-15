//! Lists the screens, then changes the main screen's scale and goes back:
//! a check of the protocol code against a running KWin.
//! `cargo run -p mados-display --example display-probe [percent]`

fn main() {
    let percent: u32 = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(125);
    let screens = mados_display::screens().unwrap_or_else(|e| panic!("screens: {e}"));
    println!("{}", serde_json::to_string_pretty(&screens).unwrap());
    println!("{}", mados_display::describe(&screens));
    let before = mados_display::change(None, &mados_display::Change::Scale { percent })
        .unwrap_or_else(|e| panic!("change: {e}"));
    let after = mados_display::screens().unwrap();
    println!("after: {}", mados_display::describe(&after));
    mados_display::restore(&before).unwrap_or_else(|e| panic!("restore: {e}"));
    println!(
        "restored: {}",
        mados_display::describe(&mados_display::screens().unwrap())
    );
}
