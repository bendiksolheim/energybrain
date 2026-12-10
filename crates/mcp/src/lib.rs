//! MCP server at `/mcp` (PLAN.md §16): the data, read-only, for an LLM such as Claude Desktop.
//! Streamable HTTP, stateless, JSON responses. The tools read through the HTTP crate's
//! [`AppState`], like the web app's pages.

pub mod hours;
pub mod setup;

use std::sync::Arc;

use axum::Router;
use energybrain_http::{AppState, Detail, blocking};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use serde_json::json;

pub use setup::{Setup, setup};

/// What the server tells the client at `initialize`: the domain and which tool answers what.
pub const INSTRUCTIONS: &str = include_str!("instructions.md");

/// The `/mcp` route. `allowed_hosts` are the `Host` names it answers to; empty means any.
pub fn router(state: AppState, setup: Setup, allowed_hosts: &[String]) -> Router {
    let setup = Arc::new(setup);
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None);
    let config = if allowed_hosts.is_empty() {
        config.disable_allowed_hosts()
    } else {
        config.with_allowed_hosts(allowed_hosts.iter().cloned())
    };
    let service: StreamableHttpService<Server, LocalSessionManager> = StreamableHttpService::new(
        move || Ok(Server::new(state.clone(), setup.clone())),
        Arc::default(),
        config,
    );
    Router::new().route_service("/mcp", service)
}

/// One request's server: the tools over the shared state.
#[derive(Clone)]
pub struct Server {
    state: AppState,
    setup: Arc<Setup>,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl Server {
    /// A server over `state` and the configuration's `setup`.
    pub fn new(state: AppState, setup: Arc<Setup>) -> Self {
        Self {
            state,
            setup,
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "Right now: mode, guard state, this hour's energy used, projection and \
                       limit, the month's top days and tier, and every device's state \
                       (setpoints, shed, override, power, learned heating power). Same JSON as \
                       /api/state: quantities are {value, unit}, times UTC."
    )]
    fn status(&self) -> Result<String, String> {
        let status = self
            .state
            .status
            .borrow()
            .clone()
            .ok_or("energybrain has not computed a status yet")?;
        let tz = self.state.site.calendar.time_zone();
        let local = status.at.to_zoned_datetime(tz.clone());
        Ok(json!({
            "local_time": local.strftime("%Y-%m-%d %H:%M:%S %:z").to_string(),
            "status": status.as_ref(),
        })
        .to_string())
    }

    #[tool(
        description = "The configuration: time zone, capacity tariff tiers and prices, target \
                       tier, safety margin, guard tuning, and every device with its kind, room, \
                       shed priority, shed delta and limits."
    )]
    fn setup(&self) -> String {
        // Plain data: serializing it can't fail.
        serde_json::to_string(self.setup.as_ref()).unwrap_or_default()
    }

    #[tool(
        description = "The meter's energy per local hour next to every device's own energy, \
                       what the devices track together and what is not measured, and whether \
                       the hour went over the target. Per hour (at most 31 days), or grouped \
                       by day (totals and peak hour), hour_of_day or weekday (hourly averages; \
                       at most 366 days). CSV."
    )]
    async fn hours(
        &self,
        Parameters(request): Parameters<hours::Request>,
    ) -> Result<String, String> {
        let site = self.state.site.clone();
        let today = site.calendar.local_date(self.state.clock.now());
        let (from, to) = hours::dates(&request, today)?;
        let (start, end) = hours::instants(&site, from, to)?;
        let query = self.state.history.clone();
        let found = blocking(move || query(start, end, Detail::Hours)).await?;
        let group = request.group.unwrap_or_default();
        Ok(hours::table(&site, from, to, group, &found))
    }
}

// The macro writes `async fn`s that don't await (rmcp's generated code, not ours).
#[allow(clippy::unused_async_trait_impl)]
#[tool_handler(router = self.tool_router)]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "energybrain",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(INSTRUCTIONS)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use energybrain_http::fixtures::{no_events, rig, rig_with};
    use rmcp::ServiceExt;
    use rmcp::model::CallToolRequestParams;
    use rmcp::service::RunningService;
    use rmcp::transport::StreamableHttpClientTransport;
    use serde_json::Value;

    use super::*;

    fn example_setup() -> Setup {
        let text = include_str!("../../../config/example.toml");
        setup(&energybrain_config::parse(text, &|_| None).unwrap())
    }

    /// A client connected over HTTP to `/mcp` on a free port.
    pub(crate) async fn client(
        state: AppState,
        hosts: &[String],
    ) -> Result<RunningService<rmcp::RoleClient, ()>, String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(state, example_setup(), hosts);
        tokio::spawn(axum::serve(listener, app).into_future());
        let transport = StreamableHttpClientTransport::from_uri(format!("http://{addr}/mcp"));
        ().serve(transport).await.map_err(|e| e.to_string())
    }

    /// Calls `tool` with `args` (a JSON object): its text and whether it is an error.
    pub(crate) async fn call(
        client: &RunningService<rmcp::RoleClient, ()>,
        tool: &'static str,
        args: Value,
    ) -> (String, bool) {
        let mut params = CallToolRequestParams::new(tool);
        if let Value::Object(map) = args {
            params = params.with_arguments(map);
        }
        let result = client.call_tool(params).await.unwrap();
        let text = result.content[0].as_text().unwrap().text.clone();
        (text, result.is_error == Some(true))
    }

    #[tokio::test]
    async fn it_introduces_itself_and_lists_its_tools() {
        let client = client(rig(no_events()).state, &[]).await.unwrap();
        let info = client.peer_info().unwrap();
        assert_eq!(info.server_info.as_ref().unwrap().name, "energybrain");
        assert_eq!(info.instructions.as_deref(), Some(INSTRUCTIONS));
        let mut tools: Vec<_> = client
            .list_all_tools()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        tools.sort();
        assert_eq!(tools, ["hours", "setup", "status"]);
    }

    #[tokio::test]
    async fn status_is_an_error_until_the_engine_reports() {
        let rig = rig(no_events());
        let client = client(rig.state.clone(), &[]).await.unwrap();
        let (text, error) = call(&client, "status", Value::Null).await;
        assert!(error);
        assert_eq!(text, "energybrain has not computed a status yet");

        rig.status
            .send_replace(Some(Arc::new(energybrain_core::io::fixtures::status())));
        let (text, error) = call(&client, "status", Value::Null).await;
        assert!(!error);
        let json: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json["local_time"], "2026-11-15 18:20:00 +01:00");
        assert_eq!(json["status"]["used"]["value"], 1.5);
        assert_eq!(json["status"]["devices"][0]["id"], "bathroom");
    }

    #[tokio::test]
    async fn setup_is_the_configuration() {
        let client = client(rig(no_events()).state, &[]).await.unwrap();
        let (text, error) = call(&client, "setup", json!({})).await;
        assert!(!error);
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap(),
            serde_json::to_value(example_setup()).unwrap()
        );
    }

    #[tokio::test]
    async fn only_allowed_hosts_are_answered() {
        let state = rig(no_events()).state;
        assert!(
            client(state.clone(), &["energybrain.lan".to_owned()])
                .await
                .is_err()
        );
        assert!(client(state, &["127.0.0.1".to_owned()]).await.is_ok());
    }

    #[tokio::test]
    async fn hours_reads_the_history_of_the_requested_days() {
        let asked = Arc::new(std::sync::Mutex::new(vec![]));
        let seen = asked.clone();
        let history: energybrain_http::HistoryQuery = Arc::new(move |from, to, detail| {
            seen.lock().unwrap().push((from, to, detail));
            Ok(hours::tests::history())
        });
        let client = client(rig_with(no_events(), history).state, &[])
            .await
            .unwrap();
        let (text, error) = call(
            &client,
            "hours",
            json!({ "from": "2026-10-24", "to": "2026-10-26", "group": "hour_of_day" }),
        )
        .await;
        assert!(!error, "{text}");
        assert!(text.contains("\n17:00,2,4.80,5.60,"), "{text}");
        assert_eq!(
            asked.lock().unwrap().as_slice(),
            [(
                "2026-10-23T22:00:00Z".parse().unwrap(),
                "2026-10-26T23:00:00Z".parse().unwrap(),
                Detail::Hours
            )]
        );

        // The default: the seven days up to today (2026-11-15).
        let (text, _) = call(&client, "hours", json!({})).await;
        assert!(
            text.starts_with("# Energy per hour, 2026-11-09 to 2026-11-15"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn hours_reports_bad_requests_and_failing_lookups() {
        let history: energybrain_http::HistoryQuery =
            Arc::new(|_, _, _| Err("database is locked".to_owned()));
        let client = client(rig_with(no_events(), history).state, &[])
            .await
            .unwrap();
        assert_eq!(
            call(&client, "hours", json!({ "from": "2026-11-16" })).await,
            (
                "from (2026-11-16) is after to (2026-11-15)".to_owned(),
                true
            )
        );
        assert_eq!(
            call(&client, "hours", json!({})).await,
            ("database is locked".to_owned(), true)
        );
        // An argument the schema doesn't allow is an error result too.
        let (text, error) = call(&client, "hours", json!({ "group": "fortnight" })).await;
        assert!(error);
        assert!(text.contains("fortnight"), "{text}");
    }

    #[tokio::test]
    async fn a_panicking_lookup_is_an_error() {
        let history: energybrain_http::HistoryQuery = Arc::new(|_, _, _| panic!("boom"));
        let client = client(rig_with(no_events(), history).state, &[])
            .await
            .unwrap();
        let (text, error) = call(&client, "hours", json!({})).await;
        assert!(error);
        assert!(text.contains("panicked"), "{text}");
    }
}
