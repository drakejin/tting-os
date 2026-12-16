//! 표마다의 옮기기 규칙. 이 파일 한 곳에만 둔다 — 마이그레이션이 표를 더하면 여기에 규칙을 더해야 시험이 지난다.
//!
//! 표 모양(열 · 키 · 참조 · 값 목록)은 적지 않는다. 그것은 열린 SQLite 에서 읽는다([`crate::schema`]).
//! 여기에는 SQLite 가 모르는 것만 둔다: 뺄 표와 까닭, 바뀐 시각 열, 평소 쓰기가 남기는 부속 기록,
//! 넣으면 다른 루프가 그 일을 다시 하는 상태.

use tting_os_db::DbFile;

pub struct Rule {
    pub table: &'static str,
    /// 있으면 옮기지 않는다 (까닭).
    pub excluded: Option<&'static str>,
    /// `since` 가 거르는 바뀐 시각 열 (UTC ms). 없으면 `since` 와 상관없이 모두 준다.
    pub change: Option<&'static str>,
    /// 평소 쓰기가 같은 트랜잭션에 남기는 검색 색인 변경 기록.
    pub outbox: Option<Outbox>,
    /// 넣으면 다른 루프가 그 일을 다시 하는 상태. 받지 않는다.
    pub refuse: Option<Refuse>,
    /// 평소 쓰기가 저장 전에 비밀을 가리는 열.
    pub scrub: &'static [Scrub],
    /// 넣은 뒤 화면이 다시 읽을 범위 (`changed` 이벤트). memory 표는 모두 `memory` 다.
    pub scopes: &'static [&'static str],
    /// 덧붙이기만 하는 표. 있는 행은 upsert 여도 고치지 않고 건너뛴다.
    pub append_only: bool,
    pub extras: &'static [Extra],
}

/// `outbox (table_name, row_key, op)` 한 줄. 키는 열 값을 `/` 로 잇는다 (`chat_messages` 는 `<session_id>/<seq>`).
pub struct Outbox {
    pub table: &'static str,
    pub key: &'static [&'static str],
    /// 이 열이 차 있으면 `delete` (memory 원문을 거둔 `retire` 와 같다).
    pub delete_when: Option<&'static str>,
}

pub struct Refuse {
    pub column: &'static str,
    pub values: &'static [&'static str],
    pub why: &'static str,
    pub instead: &'static str,
}

pub enum Scrub {
    /// 글 열 (`tting_os_scrub::scrub`).
    Text(&'static str),
    /// JSON 글 열 (`tting_os_scrub::scrub_value`). 가릴 것이 없으면 글을 그대로 둔다.
    Json(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extra {
    /// 넣은 줄마다 `runtime/judgments.jsonl` 에 한 줄 붙인다 (앱 서버가 커밋 뒤에).
    JudgmentsLog,
    /// Slack 맡기기(`verb = handoff`) 활동은 `handoff_push` 에 `imported` 를 같이 써 앱으로 다시 넘기지 않는다.
    HandoffImported,
    /// `handoff_push` 의 `imported` 자리 줄(위)은 `insert` 여도 옮겨 온 진짜 줄로 바꾼다.
    ImportedYields,
    /// 새 행 번호(`seq`)는 0 이하로 둔다. 자동 트리거 피드(`list_activities after=<seq>`)가 다시 읽지 않는다.
    SeqBelowFeed,
    /// 관계 계약(`tting_os_store::check_rel`)을 지킨다: 관계 이름 · 양 끝 종류, src 하나에 하나뿐인 관계.
    RelContract,
}

const fn rows(
    table: &'static str,
    change: Option<&'static str>,
    scopes: &'static [&'static str],
) -> Rule {
    Rule {
        table,
        excluded: None,
        change,
        outbox: None,
        refuse: None,
        scrub: &[],
        scopes,
        append_only: false,
        extras: &[],
    }
}

const fn skip(table: &'static str, why: &'static str) -> Rule {
    Rule {
        excluded: Some(why),
        ..rows(table, None, &[])
    }
}

const OUTBOX_WHY: &str = "derived: the search index change queue; imports write their own entries in the same transaction";

const APP: &[Rule] = &[
    skip("outbox", OUTBOX_WHY),
    skip(
        "plugin_registry_cache",
        "cache: fetched again from the plugin registry",
    ),
    skip("market_cache", "cache: fetched again from the marketplace"),
    skip(
        "market_runs",
        "marketplace: runs that ran in the tting service, which keeps the original",
    ),
    skip(
        "oauth_clients",
        "secret: OAuth client registrations; connect the accounts again on the receiving side",
    ),
    Rule {
        outbox: Some(Outbox {
            table: "items",
            key: &["id"],
            delete_when: None,
        }),
        scrub: &[Scrub::Text("body")],
        ..rows("items", Some("updated_at"), &["tasks", "memos", "scrum"])
    },
    rows("item_decisions", Some("decided_at"), &["tasks"]),
    rows("task_merges", Some("merged_at"), &["tasks"]),
    rows("task_tombstones", Some("created_at"), &[]),
    rows("external_ref", Some("created_at"), &["tasks"]),
    rows("item_activity", Some("at"), &["tasks"]),
    rows("chat_sessions", Some("last_at"), &["chat"]),
    Rule {
        outbox: Some(Outbox {
            table: "chat_messages",
            key: &["session_id", "seq"],
            delete_when: None,
        }),
        scrub: &[Scrub::Text("text")],
        ..rows("chat_messages", Some("at"), &["chat"])
    },
    rows("files", Some("created_at"), &["files"]),
    rows("run_schedules", None, &["schedules"]),
    Rule {
        outbox: Some(Outbox {
            table: "runs",
            key: &["id"],
            delete_when: None,
        }),
        refuse: Some(Refuse {
            column: "state",
            values: &["queued", "planning", "working"],
            why: "the app would start the Run again",
            instead: "stopped",
        }),
        ..rows("runs", Some("updated_at"), &["runs", "tasks"])
    },
    rows("slack_handoffs", Some("created_at"), &["tasks"]),
    rows("run_triggers", Some("created_at"), &["runs"]),
    rows("trigger_cursors", Some("updated_at"), &[]),
    rows("preview_comments", Some("created_at"), &["runs"]),
    rows("batch_jobs", None, &["jobs"]),
    rows("batch_job_runs", Some("started_at"), &["jobs"]),
    rows("knowledge_candidates", Some("created_at"), &["knowledge"]),
    Rule {
        append_only: true,
        extras: &[Extra::JudgmentsLog],
        ..rows("truth_judgments", Some("at"), &["knowledge"])
    },
    rows("knowledge_checks", Some("created_at"), &["knowledge"]),
    rows("search_log", Some("at"), &[]),
    Rule {
        refuse: Some(Refuse {
            column: "state",
            values: &["queued", "sending"],
            why: "the app would send it again",
            instead: "held",
        }),
        ..rows("outputs", Some("created_at"), &["outputs"])
    },
    rows("watches", Some("created_at"), &["watch"]),
    rows("watch_refs", None, &["watch"]),
    rows("watch_links", Some("first_seen"), &["watch"]),
    rows("watch_checks", Some("checked_at"), &["watch"]),
    rows("note_activity", Some("at"), &["note"]),
    rows("notices", Some("created_at"), &["notices"]),
    rows("window_folder_kinds", None, &["folders"]),
    rows("window_folders", Some("updated_at"), &["folders"]),
    rows("window_task_folders", None, &["folders", "tasks"]),
    rows("window_icon_cells", None, &["folders"]),
    rows("window_folder_imports", Some("imported_at"), &["folders"]),
];

const MEMORY: &[Rule] = &[
    skip("outbox", OUTBOX_WHY),
    Rule {
        outbox: Some(Outbox {
            table: "items",
            key: &["id"],
            delete_when: Some("invalid_at"),
        }),
        scrub: &[
            Scrub::Text("title"),
            Scrub::Text("body"),
            Scrub::Json("meta"),
        ],
        ..rows("items", Some("observed_at"), &["memory"])
    },
    Rule {
        scrub: &[Scrub::Json("payload")],
        append_only: true,
        extras: &[Extra::SeqBelowFeed, Extra::HandoffImported],
        ..rows("activities", Some("observed_at"), &["memory"])
    },
    // 간선의 주인은 src 원문이라 src 를 다시 색인하면 간선이 따라 바뀐다 (`tting_os_store::items::add_link`).
    Rule {
        outbox: Some(Outbox {
            table: "items",
            key: &["src"],
            delete_when: None,
        }),
        scrub: &[Scrub::Text("evidence")],
        extras: &[Extra::RelContract],
        ..rows("links", Some("created_at"), &["memory"])
    },
    rows("link_history", Some("invalid_at"), &["memory"]),
    rows("identities", Some("created_at"), &["memory"]),
    rows("subscriptions", Some("created_at"), &["memory"]),
    rows("sync_state", Some("synced_at"), &["memory"]),
    rows("collect_runs", Some("started_at"), &["memory"]),
    rows("watched_threads", None, &["memory"]),
    rows("link_refs", Some("checked_at"), &["memory"]),
    rows("topic_rules", Some("created_at"), &["memory"]),
    rows("topic_overrides", Some("decided_at"), &["memory"]),
    rows("enrich_runs", Some("started_at"), &["memory"]),
    Rule {
        extras: &[Extra::ImportedYields],
        ..rows("handoff_push", Some("pushed_at"), &["memory"])
    },
];

/// 규칙이 없는 표 (마이그레이션이 더했지만 여기에 아직 없다). 옮기지 않는다.
static UNKNOWN: Rule = skip("", "no transfer rule for this table yet");

pub fn rules(db: DbFile) -> &'static [Rule] {
    match db {
        DbFile::App => APP,
        DbFile::Memory => MEMORY,
    }
}

pub fn rule(db: DbFile, table: &str) -> &'static Rule {
    rules(db)
        .iter()
        .find(|r| r.table == table)
        .unwrap_or(&UNKNOWN)
}

impl Rule {
    pub fn has(&self, e: Extra) -> bool {
        self.extras.contains(&e)
    }
}
