//! TEMPORARY(rebaseline): one-time handoff for libraries at 0032, 0033 or 0034.
//!
//! Retire once every deployed database records a successful `create library schema`
//! in `_sqlx_migrations` and direct upgrades from those versions are no longer needed.
//! Remove this module and its tests, restore the direct `migrator.run` call in
//! `run_migrations`, and update the README upgrade instructions. Keep the
//! initial schema migration and its restart test.

use anyhow::ensure;
use sqlx::{Connection, Executor, SqliteConnection, migrate::Migrator};

const BASELINE: i64 = 20261216100553;

pub(super) async fn adopt(conn: &mut SqliteConnection, migrator: &Migrator) -> anyhow::Result<()> {
    let mut tx = conn.begin_with("BEGIN IMMEDIATE").await?;
    let history: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT version, success, hex(checksum) FROM _sqlx_migrations ORDER BY version",
    )
    .fetch_all(&mut *tx)
    .await?;
    if history.first().is_some_and(|row| row.0 == BASELINE) {
        // Another server completed the switch while we waited for the write lock.
        return Ok(tx.rollback().await?);
    }
    // 0034 was a standalone migration, not an addition to the 0001–0033 chain.
    let (first, version) = match history.as_slice() {
        [(34, _, _)] => (34, 34),
        rows if matches!(rows.len(), 32 | 33) => (1, rows.len()),
        _ => anyhow::bail!("expected migration history through 0032/0033 or standalone 0034"),
    };
    for (expected, (id, success, checksum)) in (first..=version).zip(&history) {
        ensure!(
            *id == expected as i64 && *success == 1 && checksum == CHECKSUMS[expected - 1],
            "unexpected SQLx migration record at version {expected:04}"
        );
    }

    if version == 32 {
        let pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM legacy_book_covers)")
            .fetch_one(&mut *tx)
            .await?;
        ensure!(
            !pending,
            "finish importing staged covers with the previous server first"
        );
        tx.execute("DROP TABLE legacy_book_covers").await?;
    }

    // Never replay the baseline DDL on the user's library.
    let mut reference = SqliteConnection::connect("sqlite::memory:").await?;
    migrator.run_to(BASELINE, &mut reference).await?;
    ensure!(
        schema(&mut tx).await? == schema(&mut reference).await?,
        "library schema differs from the initial schema"
    );
    let local: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sources WHERE id='local' AND kind='local')",
    )
    .fetch_one(&mut *tx)
    .await?;
    ensure!(local, "missing local source");
    ensure!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_optional(&mut *tx)
            .await?
            .is_none(),
        "foreign key violation in library"
    );

    tx.execute("DELETE FROM _sqlx_migrations").await?;
    // Let SQLx record its own checksum. Later migrations must run normally.
    migrator.skip(&mut *tx, Some(BASELINE)).await?;
    tx.commit().await?;
    tracing::info!(
        version,
        baseline = BASELINE,
        "adopted the initial library schema"
    );
    Ok(())
}

async fn schema(conn: &mut SqliteConnection) -> sqlx::Result<Vec<String>> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL
         AND name NOT GLOB 'sqlite_*' AND name <> '_sqlx_migrations' ORDER BY type, name",
    )
    .fetch_all(conn)
    .await?;
    // ALTER TABLE quoted the two renamed tables and added spaces before punctuation.
    Ok(rows
        .into_iter()
        .map(|sql| {
            sql.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace("CREATE TABLE \"chapters\"", "CREATE TABLE chapters")
                .replace("CREATE TABLE \"plugin_state\"", "CREATE TABLE plugin_state")
                .replace(" ,", ",")
                .replace(" )", ")")
        })
        .collect())
}

#[cfg(test)]
mod tests;

// SQLx SHA-384 checksums for versions 0001 through 0034, in order.
const CHECKSUMS: [&str; 34] = [
    "83A643E61D5E1D4C6DD213762DFFC44B572D909C19E666AC023EB4FD93B0AD919835D4EB39DC8DF3C5F2C02C2509A8EC",
    "27E0628B962599BAD336BEF356A49D8C1F340D42A37FB0D1B78BB524289FCDADB01610FA72810D8E4AFC5574C62CF549",
    "05AF8390EFBD5E1B104E87C734D707799A5DAD8D54812B6895628F276D02F970626E1E903AD216108DE05B9D3E63A1BF",
    "ED4E6BB87C35B917D4FCB6F54AF91BB772E21BC1DF9FAE551C28CE7B5EFCFDF8AD368EBF8565B4F3931B1E2CDDC76F3E",
    "4B2D43E547E55E76486D6C233A570C14A84AFBFAFE09E2EC56300CEF96EE79E09603DDD84FBA28B99EDC928B7F06F43C",
    "D311C2F896BA233152A97884AFC2D9C7566ED2219BB1C836D0615AFF347040D0C73CF41D33CD9BBC279CF596635B1165",
    "DFED5D0F63F6C1D7F092820CA1B993C4E9CFAC0DF3DF7A186368B831AFCDF55CDB0E6C8E2A61A2671BA1FC1881E72ABC",
    "D67C8098CB29550BDC1E76395068CC9A933A82B5ED139D841BEDFD9B36F3C4A0EE468A1B139576BD007F8E55670B1015",
    "C9397C88CAC4CC79D2EC475624229E04549FBDD4D622CBDF93AC4E7BC013EA9FCC12580168264BF0C124B9D84A4CDC41",
    "D291AFC0E4A68B46FCE7364BFC54C4387DF04EF12A4A869EFF4C05D20D4C620ED9F3F69A8B370C806AA0E72106A08BCE",
    "255A3257964A2E6C29CD294700F73DF5726321D71BE0BD3FF14BA9A144ED32E26DF7318084B8D36451D83478BA057A8B",
    "1EE9B783304BFDA69B1977861EE4F593414E9275DE8EEB0226BD86FB3581AA0538BA0CD24F7D018B4042A7B9B0E8FBD5",
    "09E9F5AFBB69B6DD8E2E4990F6F975F05570A201961A340FE2BA1EB41FCAA3E0ED36A532ED52DE048F8C2D360578B47C",
    "EE719CCEECCCF0986E643E797F81CF064F203BD520E88AA98833EC47B40F2078A282EE0B697876626076BAD87A899D1B",
    "DC7F6FE74ADD09F97A82509B1AF7476DD27761C54309A96B789FFED37523700B5ABDF22D8D472EB003C3F32994393DBC",
    "C4B63362D6B7E13AB731C2414690F87C9B3637F211CBA5D0470D348662BAAEE95ECC766F85B664F957A9B9C144E653EC",
    "8BBE33D8C5BDA7FAB4AEB781BA12A918567C5273E3BD1C544D8C6ADD02D2879E822BAB080D4D2423D35B51F1A35FFEB4",
    "AC9ED9FC95A461BEFB75F846DA9E5143ECC26D240D21F3B13B4C5A40C7E8C83A68AB38C452063D475B1D22669EA5A75F",
    "2BDC9D3BF8E946F6D505A286C77EC30AE43A5C0AA2D6C39C7292B9EDFD80E4E53AB7219DBE673ED5127479A8F8B423FF",
    "BE7BB9E4AD5EBACB56BD88A9A92F8FD9FB7BCA3F2E49C1B850AE1D15B0C019115CC06075AD88DE708D26DED0A8A0E494",
    "592B44FA24DDEA809F7476E92167AB543DB2F28E0D3FF54C101E3A5B711F1D94E7623F3384AB4714ED338333021F8016",
    "CD5EA857A6F649F61200E4CF01DDF7CC876366316AFB2BD500492002BEE8AE38E0AEF4490490EAB394722CFA4FAE7F74",
    "B772DD14716049DCF96606412FB4D5C469C73685984994389593DF9C6B9EF49485003902AE88C557A95F8B1EEBB23FAA",
    "18E49E02D57476A400E8C34CE116B9004B91F474435BB850E46AA32D2CC4E69D64EC4A22DCA71A49EFA61C35954D835D",
    "88FB662925CEADB40DAF88BAFB3500BC4922EEC1044AA6932D0DEC4C4849B568DEB3BFC01944E27E74E0F96ACC28C6FB",
    "3020F1783AB580A3B683B2F97EC9E909A64D7DA215C1198E3926A8F959A190038871ADE7F2E7774F1C356F7D33EC8053",
    "467170726F1F2F2477789F61477AFC2E9DCE16EB954A7E3F993F20AE78A4B9D5261F9734268BDD262A0F77CA36DA13C0",
    "0BFF659FDD8F04AF4AFCEFD2D94B15238EB651AD671C660969A2B27559DC12CEC042C1E912C82BE9C0B2988E9C244B60",
    "D649534DB6AD5284D5E58ED8851930CBFF87567208FBDE5842DD2865865AFCD1D5D65EEFB7BFA4FD4ED1161408FAE751",
    "C7512F973F99D699677ECB8E0D01D804F064C25A766F5D791517218F924BB06A3694B6CC9F4BE849AD046C94E4D6B540",
    "378E24E8583A8957BA0636C737D0C98F8FD700DA5512C4EF206B7A21126428D17A31B80C8CF14C70F6C9B1BBCD318D19",
    "B2E2B977ACAD28B12C2B3AFC48659C50998424250BAE48511B184C888B47B8D3CB0D9669C573BC8855EF04282F4A1723",
    "FED2540359896E24A683B741F0E204522142C025F0A2FCE4D372734BB34D5CAC32334949778E3046E0E061BFE81731DB",
    "46405CA573209D2AEE6899C29E84D245AC42AC7281548A70C07B02811B2D5A8A9F98F9F0230E167EDC10E1E2EAF12D5F",
];
