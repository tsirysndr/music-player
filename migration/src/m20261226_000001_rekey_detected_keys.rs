use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

/// Throw away keys detected by the correlation detector so the KeyFinder one
/// recomputes them.
///
/// The earlier detector put most of a library in F and A minor. Rows whose key
/// came from the file's own tag are stored with a confidence of exactly 0.95
/// and are kept; every other key was a guess. The analysis rows go, not just
/// the columns, because the background pass refills tracks with no analysis
/// row, and the key is cleared on the track so a listing does not keep showing
/// the guess until then.
#[derive(DeriveMigrationName)]
pub struct Migration;

const DETECTED: &str =
    "key IS NOT NULL AND (key_confidence IS NULL OR abs(key_confidence - 0.95) > 0.000001)";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared(&format!(
            "UPDATE track SET key = NULL WHERE id IN \
             (SELECT track_id FROM track_analysis WHERE source = '' AND {DETECTED})"
        ))
        .await?;
        db.execute_unprepared(&format!("DELETE FROM track_analysis WHERE {DETECTED}"))
            .await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
