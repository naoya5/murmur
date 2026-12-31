//! Search only retained, completed captures in one read snapshot. Keep turn identity and time,
//! not a second copy of private text. The selected, revision-checked detail supplies the words.
use super::{MeetingRow, Store, StoreError, TurnId, meeting_row, ref_opt_str, ref_str};
use murmur_core::meetings::{MeetingTag, SCHEMA_VERSION};
mod matcher;
use matcher::{Query, Rank};

#[derive(Default)]
pub struct MatchLocation {
    best: Option<(TurnId, u64)>,
    ordinals: Vec<TurnId>,
}

impl MatchLocation {
    pub fn first(&self) -> Option<(TurnId, u64)> {
        self.best
    }
    pub fn includes(&self, id: TurnId) -> bool {
        self.ordinals.binary_search(&id).is_ok()
    }
}

impl Store {
    pub fn search_meetings(
        &self,
        query: &str,
        cutoff_ms: i64,
    ) -> Result<Vec<(MeetingRow, MatchLocation)>, StoreError> {
        self.search_meetings_in_tag(query, cutoff_ms, None)
    }
    pub(crate) fn search_meetings_in_tag(
        &self,
        query: &str,
        cutoff_ms: i64,
        tag: Option<&MeetingTag>,
    ) -> Result<Vec<(MeetingRow, MatchLocation)>, StoreError> {
        let Some(needle) = Query::new(query) else {
            return Ok(vec![]);
        };
        // Slash dates remain supported without equating slash/hyphen in the actual transcript.
        let date_query = query.replace(['/', '／'], "-");
        let date = Query::new(&date_query);
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        let mut meetings = tx.prepare_cached(concat!(
            "SELECT ", meeting_select_columns!(),
            ", strftime('%Y-%m-%d %H:%M', started_at_ms/1000, 'unixepoch', 'localtime')
             FROM meetings WHERE started_at_ms >= ?1 AND state IN ('ready','partial') AND schema_version=?2
             AND (?3 IS NULL OR id IN (SELECT meeting_id FROM meeting_tags WHERE label=?3))
             ORDER BY started_at_ms DESC, id DESC"
        ))?;
        let mut turns = tx.prepare_cached("SELECT ordinal, start_frame, text FROM meeting_turns WHERE meeting_id=?1 ORDER BY ordinal")?;
        let mut out = Vec::new();
        let mut rows = meetings.query(rusqlite::params![
            cutoff_ms,
            SCHEMA_VERSION,
            tag.map(MeetingTag::as_str)
        ])?;
        while let Some(row) = rows.next()? {
            let mut rank = ref_opt_str(row, 5)?
                .and_then(|title| needle.rank(title))
                .max(ref_opt_str(row, 13)?.and_then(|s| date.as_ref()?.rank(s)));
            let mut best = None;
            let mut ordinals = Vec::new();
            let mut parts = turns.query([ref_str(row, 0)?])?;
            while let Some(t) = parts.next()? {
                if let Some(score) = needle.rank(ref_str(t, 2)?) {
                    let id = TurnId(t.get(0)?);
                    let frame = u64::try_from(t.get::<_, i64>(1)?)
                        .map_err(|_| StoreError::BadValue("meeting_turns.start_frame"))?;
                    rank = rank.max(Some(score));
                    ordinals.push(id);
                    if best.is_none_or(|(r, f, i): (Rank, u64, TurnId)| {
                        score > r || (score == r && (frame, id) < (f, i))
                    }) {
                        best = Some((score, frame, id));
                    }
                }
            }
            if let Some(rank) = rank {
                out.push((
                    rank,
                    meeting_row(row)??,
                    MatchLocation {
                        best: best.map(|(_, f, i)| (i, f)),
                        ordinals,
                    },
                ));
            }
        }
        // Stable sort: equally ranked records retain newest-first + id ordering.
        out.sort_by_key(|(rank, _, _)| std::cmp::Reverse(*rank));
        Ok(out.into_iter().map(|(_, m, h)| (m, h)).collect())
    }
}
