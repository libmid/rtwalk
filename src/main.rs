use std::{env, error::Error, sync::Arc};

use async_graphql::{http::GraphiQLSource, Schema};
use async_graphql_axum::{GraphQLRequest, GraphQLResponse, GraphQLSubscription};
use axum::{
    extract::{FromRef, State},
    http::{header::CONTENT_TYPE, HeaderValue, Method},
    response::{Html, IntoResponse},
    routing::{get, post},
    Router,
};
use cliparser::{
    help, parse_process,
    types::{Argument, ArgumentOccurrence, ArgumentValueType, CliSpec, CliSpecMetaInfo},
};
use dotenvy::dotenv;
use lettre::{transport::smtp::authentication::Credentials, AsyncSmtpTransport, Tokio1Executor};
use opendal::Operator;
use rtwalk::{
    gql::{ApiInfo, MergedMutationRoot, MergedQueryRoot, Subscription},
    rte::{rte_sse_handler, spawn_rte_bridge},
    state::{self, Auth},
};
use rustis::client::Client;
use rusty_paseto::generic::{Local, PasetoSymmetricKey, V4};
use surrealdb::{engine::remote::ws::Ws, opt::auth::Root, Surreal};
use tokio::net::TcpListener;
use tower_cookies::{CookieManagerLayer, Cookies, Key};
use tower_http::cors::CorsLayer;
use tracing::info;

#[derive(Clone)]
struct AppState {
    schema: Schema<MergedQueryRoot, MergedMutationRoot, Subscription>,
    state: state::State,
}

impl FromRef<AppState> for Schema<MergedQueryRoot, MergedMutationRoot, Subscription> {
    fn from_ref(input: &AppState) -> Self {
        input.schema.clone()
    }
}

impl FromRef<AppState> for state::State {
    fn from_ref(input: &AppState) -> Self {
        input.state.clone()
    }
}

async fn graphiql() -> impl IntoResponse {
    Html(
        GraphiQLSource::build()
            .credentials(async_graphql::http::Credentials::Include)
            .endpoint("/")
            .subscription_endpoint("/ws")
            .finish(),
    )
}

async fn gql(
    State(schema): State<Schema<MergedQueryRoot, MergedMutationRoot, Subscription>>,
    cookies: Cookies,
    request: GraphQLRequest,
) -> GraphQLResponse {
    schema
        .execute(request.into_inner().data(cookies).data(Auth::default()))
        .await
        .into()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let _ = dotenv();
    tracing_subscriber::fmt::init();
    let mut spec = CliSpec::new();

    spec = spec
        .set_meta_info(Some(CliSpecMetaInfo {
            version: Some("0.1.0".into()),
            description: Some("A simple forum backend".into()),
            project: Some("rtwalk".into()),
            help_post_text: None,
            author: None,
        }))
        .add_command("rtwalk")
        .add_argument(Argument {
            name: "host".into(),
            key: vec!["--host".into(), "-h".into()],
            argument_occurrence: ArgumentOccurrence::Single,
            value_type: ArgumentValueType::Single,
            default_value: Some("127.0.0.1".into()),
            help: None,
        })
        .add_argument(Argument {
            name: "port".into(),
            key: vec!["--port".into(), "-p".into()],
            argument_occurrence: ArgumentOccurrence::Single,
            value_type: ArgumentValueType::Single,
            default_value: Some("4001".into()),
            help: None,
        })
        .set_positional_argument(None);
    let res = parse_process(&spec).expect(&help(&spec));

    let redis = Client::connect(env::var("REDIS_URL").expect("REDIS_URL")).await?;
    let pubsub_redis = Client::connect(env::var("REDIS_URL").expect("REDIS_URL")).await?;

    let surreal_client = Surreal::new::<Ws>(env::var("DB_URL").expect("DB_URL")).await?;

    let db_user = env::var("DB_USER").unwrap_or_else(|_| "root".to_string());
    let db_password = env::var("DB_PASSWORD").unwrap_or_else(|_| "root".to_string());
    let db_ns = env::var("DB_NS").unwrap_or_else(|_| "dev".to_string());
    let db_name = env::var("DB_NAME").unwrap_or_else(|_| "rtwalk".to_string());

    surreal_client
        .signin(Root {
            username: db_user,
            password: db_password,
        })
        .await?;

    surreal_client.use_ns(db_ns).use_db(db_name).await?;

    let cookies_key = env::var("COOKIE_KEY").expect("COOKIE_KEY");
    if cookies_key.len() < 64 {
        return Err("COOKIE_KEY must be at least 64 bytes".into());
    }
    let secure_cookies = !matches!(
        env::var("COOKIE_SECURE").ok().as_deref(),
        Some("false") | Some("0")
    );

    let site_name = env::var("SITE_NAME").unwrap_or_else(|_| "DreamH".to_string());
    let rte_url = env::var("RTE_URL").unwrap_or_else(|_| "http://127.0.0.1:4001/rte".to_string());
    let vc_url = env::var("MISOSOUP_URL").unwrap_or_else(|_| "ws://localhost:4002/ws".to_string());

    let smtp = if matches!(
        env::var("SMTP_ENABLED").ok().as_deref(),
        Some("true") | Some("1")
    ) {
        let from_name = env::var("SMTP_FROM_NAME")?;
        let from_email = env::var("SMTP_FROM")?;
        let username = env::var("SMTP_USERNAME")?;
        let password = env::var("SMTP_PASSWORD")?;
        let relay = env::var("SMTP_RELAY")?;
        let port = env::var("SMTP_PORT")
            .unwrap_or_else(|_| "587".to_string())
            .parse::<u16>()?;

        let mailer = AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&relay)?
            .credentials(Credentials::new(username, password))
            .port(port)
            .build();

        Some(state::SmtpConfig {
            from_name,
            from_email,
            mailer,
        })
    } else {
        None
    };

    let cors_origins = env::var("CORS_ORIGINS").unwrap_or_else(|_| {
        "https://dreamh.net,http://localhost:3001,http://localhost:3000".to_string()
    });
    let allowed_origins = cors_origins
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<HeaderValue>())
        .collect::<Result<Vec<_>, _>>()?;

    let opendal_service_builder = opendal::services::Fs::default().root("data/");

    let (rte_tx, _) = tokio::sync::broadcast::channel(256);
    spawn_rte_bridge(pubsub_redis, rte_tx.clone()).await?;

    let state = state::State {
        inner: Arc::new(state::InnerState {
            site_name,
            info: ApiInfo {
                major: 0,
                minor: 1,
                bugfix: 0,
                rte: rte_url,
                vc: vc_url,
            },
            redis,
            rte_tx,
            db: surreal_client,
            op: Operator::new(opendal_service_builder)?.finish(),
            cookie_key: Key::from(cookies_key.as_bytes()),
            paseto_key: PasetoSymmetricKey::<V4, Local>::from(rusty_paseto::prelude::Key::from(
                cookies_key[..32].as_bytes(),
            )),
            smtp,
            secure_cookies,
        }),
    };

    let schema = Schema::build(
        MergedQueryRoot::default(),
        MergedMutationRoot::default(),
        Subscription,
    )
    .data(state.clone())
    .finish();

    let app = Router::new()
        .route("/", get(graphiql).post(gql))
        .route("/rte", post(rte_sse_handler))
        .route_service("/ws", GraphQLSubscription::new(schema.clone()))
        .layer(
            CorsLayer::new()
                .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
                .allow_origin(allowed_origins)
                .allow_credentials(true)
                .allow_headers([CONTENT_TYPE]),
        )
        .layer(CookieManagerLayer::new())
        .with_state(AppState { schema, state });

    let port = &res.argument_values.get("port").unwrap()[0];
    let host = &res.argument_values.get("host").unwrap()[0];

    let listener = TcpListener::bind(format!("{}:{}", &host, &port,)).await?;

    info!("Starting server at {}:{}", host, port);

    drop(spec);
    drop(res);

    axum::serve(listener, app).await?;

    Ok(())
}
