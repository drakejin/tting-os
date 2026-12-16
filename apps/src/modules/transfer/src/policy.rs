//! 표마다의 옮기기 규칙. 이 파일 한 곳에만 둔다 — 마이그레이션이 표를 더하면 여기에 규칙을 더해야 시험이 지난다.
//!
//! 표 모양(열 · 주 키 · 참조 · 값 목록 · 기본값)은 적지 않는다. 그것은 열린 SQLite 에서 읽는다([`crate::schema`]).
//! 여기에는 SQLite 가 모르는 것만 둔다: 뺄 표와 까닭, 줄 번호 표의 자연 열쇠, 바뀐 시각 열,
//! 평소 쓰기가 남기는 부속 기록, 넣으면 다른 루프가 그 일을 다시 하는 상태.

use tting_os_db::DbFile;

pub struct Rule {
    pub table: &'static str,
    /// 있으면 옮기지 않는다 (까닭).
    pub excluded: Option<&'static str>,
    /// 주 키가 정수 줄 번호(`INTEGER PRIMARY KEY`)인 표에서 같은 행을 찾는 열. 줄 번호는 데이터 폴더마다
    /// 따로 매기므로 넣을 때 받지 않고 새로 매긴다. 다른 표는 주 키로 찾는다.
    pub natural_key: Option<&'static [&'static str]>,
    /// `since` 가 거르는 바뀐 시각 열 (UTC ms). 그 표를 고치는 쓰기가 늘 고치는 열만 둔다.
    /// 없으면 `since` 와 상관없이 모두 준다.
    pub change: Option<&'static str>,
    /// 평소 쓰기가 같은 트랜잭션에 남기는 검색 색인 변경 기록.
    pub outbox: Option<Outbox>,
    /// 넣으면 다른 루프가 그 일을 다시 하는 상태. 다른 값으로 바꿔 넣고 답의 `adjusted` 에 적는다.
    pub adjust: Option<Adjust>,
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

/// `column` 이 `from` 가운데 하나면 `to` 로 넣는다.
pub struct Adjust {
    pub column: &'static str,
    pub from: &'static [&'static str],
    pub to: &'static str,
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
    /// 새 줄 번호(`seq`)를 음수 칸에서 넣은 차례로 매긴다. 자동 트리거 피드(`list_activities after=<seq>`, `after` ≥ 0)가
    /// 넣은 활동을 새 활동으로 읽지 않고, 넣은 활동끼리의 차례는 지킨다.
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
        natural_key: None,
        change,
        outbox: None,
        adjust: None,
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
    skip(
        "trigger_cursors",
        "operational: points at memory activity row numbers, which the receiving side numbers anew",
    ),
    skip(
        "instance",
        "identity of this data folder (get_data_schema `instance`); each folder keeps its own",
    ),
    Rule {
        natural_key: Some(&["id"]),
        outbox: Some(Outbox {
            table: "items",
            key: &["id"],
            delete_when: None,
        }),
        scrub: &[Scrub::Text("body")],
        ..rows("items", None, &["tasks", "memos", "scrum"])
    },
    rows("item_decisions", Some("decided_at"), &["tasks"]),
    rows("task_merges", None, &["tasks"]),
    rows("task_tombstones", Some("created_at"), &[]),
    rows("external_ref", Some("created_at"), &["tasks"]),
    Rule {
        natural_key: Some(&["item_id", "action", "actor", "at"]),
        ..rows("item_activity", Some("at"), &["tasks"])
    },
    rows("chat_sessions", None, &["chat"]),
    Rule {
        outbox: Some(Outbox {
            table: "chat_messages",
            key: &["session_id", "seq"],
            delete_when: None,
        }),
        scrub: &[Scrub::Text("text")],
        ..rows("chat_messages", None, &["chat"])
    },
    rows("files", None, &["files"]),
    rows("run_schedules", None, &["schedules"]),
    Rule {
        outbox: Some(Outbox {
            table: "runs",
            key: &["id"],
            delete_when: None,
        }),
        adjust: Some(Adjust {
            column: "state",
            from: &["queued", "planning", "working", "waiting"],
            to: "stopped",
        }),
        ..rows("runs", None, &["runs", "tasks"])
    },
    rows("slack_handoffs", None, &["tasks"]),
    rows("run_triggers", None, &["runs"]),
    rows("preview_comments", None, &["runs"]),
    rows("batch_jobs", None, &["jobs"]),
    rows("batch_job_runs", None, &["jobs"]),
    rows("knowledge_candidates", None, &["knowledge"]),
    Rule {
        natural_key: Some(&["subject", "verdict", "decided_by", "at"]),
        append_only: true,
        extras: &[Extra::JudgmentsLog],
        ..rows("truth_judgments", Some("at"), &["knowledge"])
    },
    rows("knowledge_checks", None, &["knowledge"]),
    Rule {
        natural_key: Some(&["surface", "query", "at"]),
        ..rows("search_log", Some("at"), &[])
    },
    Rule {
        adjust: Some(Adjust {
            column: "state",
            from: &["queued", "sending"],
            to: "held",
        }),
        ..rows("outputs", None, &["outputs"])
    },
    rows("watches", None, &["watch"]),
    rows("watch_refs", None, &["watch"]),
    rows("watch_links", None, &["watch"]),
    Rule {
        natural_key: Some(&["watch_id", "checked_at"]),
        ..rows("watch_checks", Some("checked_at"), &["watch"])
    },
    Rule {
        natural_key: Some(&["path", "action", "actor", "at"]),
        ..rows("note_activity", None, &["note"])
    },
    rows("notices", None, &["notices"]),
    rows("window_folder_kinds", None, &["folders"]),
    rows("window_folders", None, &["folders"]),
    rows("window_task_folders", None, &["folders", "tasks"]),
    rows("window_icon_cells", None, &["folders"]),
    rows("window_folder_imports", Some("imported_at"), &["folders"]),
];

const MEMORY: &[Rule] = &[
    skip("outbox", OUTBOX_WHY),
    Rule {
        natural_key: Some(&["id"]),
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
        ..rows("items", None, &["memory"])
    },
    Rule {
        natural_key: Some(&["id"]),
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
        ..rows("links", Some("observed_at"), &["memory"])
    },
    Rule {
        natural_key: Some(&["src", "dst", "rel", "valid_at", "invalid_at"]),
        ..rows("link_history", Some("invalid_at"), &["memory"])
    },
    Rule {
        natural_key: Some(&["source", "account_id"]),
        ..rows("identities", None, &["memory"])
    },
    rows("subscriptions", None, &["memory"]),
    rows("sync_state", Some("synced_at"), &["memory"]),
    Rule {
        natural_key: Some(&["subscription_id", "started_at"]),
        ..rows("collect_runs", None, &["memory"])
    },
    rows("watched_threads", None, &["memory"]),
    rows("link_refs", Some("checked_at"), &["memory"]),
    Rule {
        natural_key: Some(&["topic_id", "project_id"]),
        ..rows("topic_rules", Some("created_at"), &["memory"])
    },
    rows("topic_overrides", Some("decided_at"), &["memory"]),
    Rule {
        natural_key: Some(&["stage", "started_at"]),
        ..rows("enrich_runs", None, &["memory"])
    },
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
