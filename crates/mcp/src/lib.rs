//! MCP server at `/mcp`: the data, read-only, for an LLM such as Claude Desktop.
//! Streamable HTTP, stateless, JSON responses. The tools read through the HTTP crate's
//! [`AppState`], like the web app's pages.

pub mod events;
pub mod hours;
pub mod house;
pub mod month;
pub mod range;
pub mod setup;
pub mod shedding;

use std::sync::Arc;

use axum::Router;
use energybrain_http::{AppState, Detail, History, MAX_EVENTS, blocking};
use energybrain_view::history;
use jiff::Timestamp;
use jiff::civil::Date;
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
        let group = request.group.unwrap_or_default();
        let (from, to) =
            self.grouped_dates(request.from.as_deref(), request.to.as_deref(), group)?;
        let (_, found) = self.read(from, to, Detail::Hours).await?;
        Ok(hours::table(&self.state.site, from, to, group, &found))
    }

    #[tool(
        description = "Minutes each heater was shed (held below its normal setpoint by the \
                       guard, Active mode only) out of the minutes sampled, with totals and \
                       shares per heater. Per hour (at most 31 days), or added up by day, \
                       hour_of_day or weekday (at most 366 days). Samples are kept 90 days by \
                       default. CSV."
    )]
    async fn shedding(
        &self,
        Parameters(request): Parameters<shedding::Request>,
    ) -> Result<String, String> {
        let group = request.group.unwrap_or_default();
        let (from, to) =
            self.grouped_dates(request.from.as_deref(), request.to.as_deref(), group)?;
        let (_, found) = self.read(from, to, Detail::Shed).await?;
        Ok(shedding::table(
            &self.state.site,
            from,
            to,
            group,
            &found.shed,
        ))
    }

    #[tool(
        description = "The guard's decisions (shed, release, charger limit), the user's \
                       overrides, unreachable limits, lost tiers and mode changes, oldest first, with what \
                       each was about (load, projection, limit, reason). Filter by kind and \
                       device. At most 31 days and 1000 events per call. CSV."
    )]
    async fn events(
        &self,
        Parameters(request): Parameters<events::Request>,
    ) -> Result<String, String> {
        let site = self.state.site.clone();
        let today = site.calendar.local_date(self.state.clock.now());
        let (from, to) = range::dates(
            request.from.as_deref(),
            request.to.as_deref(),
            today,
            events::MAX_DAYS,
            "",
        )?;
        let filter = events::filter(&site, &request, MAX_EVENTS)?;
        let (range, found) = self.read(from, to, Detail::Events(filter)).await?;
        Ok(events::table(
            &site,
            (from, to),
            range,
            &request,
            &found.events,
            MAX_EVENTS,
        ))
    }

    #[tool(
        description = "One month's capacity tariff: its top 3 days and their average, the \
                       tier and price, how many hours stayed within the target and what used \
                       the energy of those that didn't, and every day's energy, peak hour and \
                       whether it is a top day. Notes and CSV."
    )]
    async fn month(
        &self,
        Parameters(request): Parameters<month::Request>,
    ) -> Result<String, String> {
        let site = self.state.site.clone();
        let today = site.calendar.local_date(self.state.clock.now());
        let first = month::first_day(&request, today)?;
        let range = history::month_range(&site.calendar, first).map_err(String::from)?;
        let query = self.state.history.clone();
        let found = blocking(move || query(range.0, range.1, Detail::Hours)).await?;
        let view = history::month_view(&site, first, range, today, &found);
        Ok(month::table(&site, &view))
    }

    #[tool(
        description = "The house plan: storeys (bottom to top), rooms with their floor area, \
                       and which device is in which room. JSON."
    )]
    fn house(&self) -> Result<String, String> {
        let house = self
            .state
            .house
            .borrow()
            .clone()
            .ok_or("no house plan has been uploaded (the web app's /house/edit)")?;
        // Plain data: serializing it can't fail.
        Ok(serde_json::to_string(&house::plan(&self.state.site, &house)).unwrap_or_default())
    }
}

impl Server {
    /// The local dates a grouped table covers, today being the default end.
    fn grouped_dates(
        &self,
        from: Option<&str>,
        to: Option<&str>,
        group: range::Group,
    ) -> Result<(Date, Date), String> {
        let today = self.state.site.calendar.local_date(self.state.clock.now());
        range::grouped_dates(from, to, today, group)
    }

    /// The history of the local dates `[from, to]`, and the instants they cover.
    async fn read(
        &self,
        from: Date,
        to: Date,
        detail: Detail,
    ) -> Result<((Timestamp, Timestamp), History), String> {
        let (start, end) = range::instants(&self.state.site, from, to)?;
        let query = self.state.history.clone();
        let found = blocking(move || query(start, end, detail)).await?;
        Ok(((start, end), found))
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
        let text = include_str!("../../../docs/config.example.toml");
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
        assert_eq!(
            tools,
            [
                "events", "hours", "house", "month", "setup", "shedding", "status"
            ]
        );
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
            client(state.clone(), &["energybrain.local".to_owned()])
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
    async fn shedding_reads_the_shed_minutes() {
        let asked = Arc::new(std::sync::Mutex::new(vec![]));
        let seen = asked.clone();
        let history: energybrain_http::HistoryQuery = Arc::new(move |from, to, detail| {
            seen.lock().unwrap().push((from, to, detail));
            Ok(History {
                shed: shedding::tests::rows(),
                ..History::default()
            })
        });
        let client = client(rig_with(no_events(), history).state, &[])
            .await
            .unwrap();
        let (text, error) = call(
            &client,
            "shedding",
            json!({ "from": "2026-10-24", "to": "2026-10-26", "group": "day" }),
        )
        .await;
        assert!(!error, "{text}");
        assert!(text.contains("\n2026-10-26,Mon,1,60,60,30\n"), "{text}");
        assert_eq!(
            asked.lock().unwrap().as_slice(),
            [(
                "2026-10-23T22:00:00Z".parse().unwrap(),
                "2026-10-26T23:00:00Z".parse().unwrap(),
                Detail::Shed
            )]
        );
        let (text, error) = call(&client, "shedding", json!({ "from": "2026-10-01" })).await;
        assert!(error);
        assert!(text.starts_with("46 days is too many"), "{text}");
    }

    #[tokio::test]
    async fn events_are_read_with_their_filter() {
        let asked = Arc::new(std::sync::Mutex::new(vec![]));
        let seen = asked.clone();
        let history: energybrain_http::HistoryQuery = Arc::new(move |from, to, detail| {
            seen.lock().unwrap().push((from, to, detail));
            Ok(History {
                events: events::tests::events(),
                ..History::default()
            })
        });
        let client = client(rig_with(no_events(), history).state, &[])
            .await
            .unwrap();
        let (text, error) = call(
            &client,
            "events",
            json!({ "from": "2026-10-24", "to": "2026-10-26", "kind": "shed", "device": "bathroom" }),
        )
        .await;
        assert!(!error, "{text}");
        assert!(
            text.contains("\n2026-10-25 02:40:00 +02:00,observe,shed,bathroom,Would shed,"),
            "{text}"
        );
        assert_eq!(
            asked.lock().unwrap().as_slice(),
            [(
                "2026-10-23T22:00:00Z".parse().unwrap(),
                "2026-10-26T23:00:00Z".parse().unwrap(),
                Detail::Events(energybrain_http::EventFilter {
                    kinds: Some(&["shed", "charger_limit"]),
                    device: Some(energybrain_core::ids::DeviceId::new("bathroom").unwrap()),
                    limit: MAX_EVENTS + 1,
                })
            )]
        );
        assert_eq!(
            call(&client, "events", json!({ "device": "sauna" })).await,
            (
                "no device \"sauna\"; the devices are bathroom, basement, car, heat_pump"
                    .to_owned(),
                true
            )
        );
        let (text, error) = call(&client, "events", json!({ "from": "2026-10-01" })).await;
        assert!(error);
        assert_eq!(text, "46 days is too many: at most 31");
        // The default: the seven days up to today (2026-11-15).
        let (text, _) = call(&client, "events", json!({})).await;
        assert!(
            text.starts_with("# Events, 2026-11-09 to 2026-11-15"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn month_reads_the_hours_of_the_month() {
        let asked = Arc::new(std::sync::Mutex::new(vec![]));
        let seen = asked.clone();
        let history: energybrain_http::HistoryQuery = Arc::new(move |from, to, detail| {
            seen.lock().unwrap().push((from, to, detail));
            Ok(month::tests::history())
        });
        let client = client(rig_with(no_events(), history).state, &[])
            .await
            .unwrap();
        let (text, error) = call(&client, "month", json!({})).await;
        assert!(!error, "{text}");
        assert!(
            text.starts_with("# Month 2026-11 (Europe/Oslo local time), through today 2026-11-15"),
            "{text}"
        );
        assert!(
            text.contains("\n2026-11-01,Sun,9.00,6.00,17:00,yes\n"),
            "{text}"
        );
        assert_eq!(
            asked.lock().unwrap().as_slice(),
            [(
                "2026-10-31T23:00:00Z".parse().unwrap(),
                "2026-11-30T23:00:00Z".parse().unwrap(),
                Detail::Hours
            )]
        );
        let (text, error) = call(&client, "month", json!({ "month": "2026-13" })).await;
        assert!(error);
        assert!(text.starts_with("month \"2026-13\""), "{text}");
    }

    #[tokio::test]
    async fn house_is_the_uploaded_plan() {
        let state = rig(no_events()).state;
        let client = client(state.clone(), &[]).await.unwrap();
        assert_eq!(
            call(&client, "house", json!({})).await,
            (
                "no house plan has been uploaded (the web app's /house/edit)".to_owned(),
                true
            )
        );
        state
            .house
            .send_replace(Some(Arc::new(house::tests::example())));
        let (text, error) = call(&client, "house", json!({})).await;
        assert!(!error, "{text}");
        let plan: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(plan["storeys"][0]["rooms"][0]["name"], "Workshop");
        assert_eq!(plan["unplaced"], json!([]));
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
