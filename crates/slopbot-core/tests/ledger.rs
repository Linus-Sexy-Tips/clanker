// SPDX-License-Identifier: AGPL-3.0-or-later

// Produced by main:src/store.ts at 03752bb using Node's node:sqlite.
use slopbot_core::{
    config::Config,
    spend::Usage,
    store::{Row, Store},
};
#[test]
fn opens_populated_node_v4_in_place() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("slopbot.db");
    std::fs::write(&path, include_bytes!("v091.sqlite"))?;
    let mut db = Store::open(&path)?;
    let day = "2026-12-22";
    assert_eq!(db.totals("2", day)?, (1500, 2000));
    assert_eq!(db.stats(day)?, [2, 2000, 14, 50, 160, 2, 4]);
    assert_eq!(db.setting("personality")?.as_deref(), Some("brief"));
    assert!(!db.mark("alert", "monthly-80", "2026-12")?);
    let p = db.policy(&Config::default())?;
    assert!(p.admins.contains("3") && p.blocked.contains("4") && p.pro_users["2"] && p.roles["7"]);
    db.change("remove", "user", "2")?;
    db.write(Row {
        user: "2".into(),
        day: day.into(),
        ts: 400,
        usage: Usage {
            cost: 333,
            ..Default::default()
        },
        ..Default::default()
    })?;
    drop(db);
    let db = Store::open(&path)?;
    assert!(!db.policy(&Config::default())?.pro_users["2"]);
    assert_eq!(db.per_user(day)?, vec![("2".into(), 1833, 2333)]);
    db.reset("2", day)?;
    assert_eq!(db.totals("2", day)?, (0, 2333));
    assert_eq!(
        rusqlite::Connection::open(path)?
            .query_row("pragma user_version", [], |r| r.get::<_, i32>(0))?,
        4
    );
    Ok(())
}
