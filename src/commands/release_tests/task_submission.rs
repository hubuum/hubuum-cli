use super::{execute, output, respond, AT};
use hubuum_client::MockTransport;
use reqwest::Method;
use serde_json::{json, Value};
use serial_test::serial;

fn export_task(status: &str) -> Value {
    json!({
        "id": 42, "kind": "export", "status": status, "created_at": AT,
        "progress": {"total_items": 1, "processed_items": 0, "success_items": 0, "failed_items": 0},
        "links": {"task": "/api/v1/tasks/42", "events": "/api/v1/tasks/42/events"}
    })
}

const EXPORT: &str = "export run --scope collections --wait --timeout 0 --output json";

#[tokio::test]
#[serial]
async fn waited_export_fetches_output_directly_after_the_terminal_poll() {
    for status in ["succeeded", "partially_succeeded"] {
        let transport = MockTransport::default();
        respond(&transport, &export_task("queued"), None);
        respond(&transport, &export_task(status), None);
        let artifact = json!({
            "items": [{"name":"inventory"}], "warnings": [],
            "meta": {"count": 1, "truncated": false, "content_type": "application/json",
                     "scope": {"kind":"collections"}}
        });
        respond(&transport, &artifact, None);
        let result = execute(&transport, EXPORT).await.unwrap();
        assert_eq!(
            output(&result)["Export"]["body"]["items"],
            artifact["items"]
        );
        let requests = transport.requests();
        let routes: Vec<_> = requests
            .iter()
            .map(|req| (&req.method, req.url.path()))
            .collect();
        assert_eq!(
            routes,
            [
                (&Method::POST, "/api/v1/exports"),
                (&Method::GET, "/api/v1/tasks/42"),
                (&Method::GET, "/api/v1/exports/42/output"),
            ]
        );
    }
}

#[tokio::test]
#[serial]
async fn unsuccessful_submission_reports_task_status_without_reading_output() {
    for status in ["failed", "cancelled"] {
        let transport = MockTransport::default();
        respond(&transport, &export_task("queued"), None);
        respond(&transport, &export_task(status), None);
        let error = execute(&transport, EXPORT).await.expect_err("task failed");
        let message = error.to_string();
        assert!(
            message.contains(status) && message.contains("42"),
            "{message}"
        );
        assert_eq!(transport.requests().len(), 2);
    }
}

#[tokio::test]
#[serial]
async fn zero_poll_interval_is_rejected_before_submission_or_lookup() {
    for command in [
        "export run --scope collections --wait",
        "import submit --file missing.json --collection demo --wait",
        "remote-target invoke sample --subject collection --collection demo --wait",
        "backup create --file backup-test.json",
        "task wait 42",
    ] {
        let transport = MockTransport::default();
        let error = execute(&transport, &format!("{command} --poll-interval 0"))
            .await
            .expect_err("zero interval");
        assert!(error.to_string().contains("at least"), "{command}: {error}");
        assert!(transport.requests().is_empty(), "{command}");
    }
}

#[tokio::test]
#[serial]
async fn mismatched_task_response_cannot_redirect_a_download() {
    for command in [EXPORT, "task output 42"] {
        let transport = MockTransport::default();
        if command == EXPORT {
            respond(&transport, &export_task("queued"), None);
        }
        let mut terminal = export_task("succeeded");
        terminal["id"] = json!(43);
        respond(&transport, &terminal, None);
        let error = execute(&transport, command).await.expect_err("ID mismatch");
        assert!(
            error.to_string().to_ascii_lowercase().contains("task 42"),
            "{error}"
        );
        assert_eq!(
            transport.requests().len(),
            1 + usize::from(command == EXPORT)
        );
    }
}
