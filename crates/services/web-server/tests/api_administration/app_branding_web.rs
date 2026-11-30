use crate::common::{init_test_mm, Result};
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::Value;
use serial_test::serial;
use tower::ServiceExt;

async fn get_json(app: &axum::Router, uri: &str) -> Result<(StatusCode, Value)> {
	let req = Request::builder()
		.method("GET")
		.uri(uri)
		.body(Body::empty())?;
	let res = app.clone().oneshot(req).await?;
	let status = res.status();
	let body = to_bytes(res.into_body(), usize::MAX).await?;
	Ok((status, serde_json::from_slice::<Value>(&body)?))
}

#[serial]
#[tokio::test]
async fn test_app_branding_is_public_without_exposing_protected_routes() -> Result<()>
{
	std::env::set_var("E2BR3_APP_NAME", " Qaris ");
	std::env::set_var("E2BR3_APP_SHORT_NAME", " Qaris PV ");
	let app = web_server::app(init_test_mm().await?)?;
	let (status, body) = get_json(&app, "/api/app/branding").await?;
	assert_eq!(status, StatusCode::OK, "{body:?}");
	assert_eq!(
		body,
		serde_json::json!({"data": {"appName": "Qaris", "appShortName": "Qaris PV"}})
	);
	for uri in ["/api/cases", "/api/users", "/api/organizations"] {
		let (status, body) = get_json(&app, uri).await?;
		assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}: {body:?}");
	}
	std::env::remove_var("E2BR3_APP_NAME");
	std::env::remove_var("E2BR3_APP_SHORT_NAME");
	Ok(())
}

#[serial]
#[tokio::test]
async fn test_app_branding_rejects_missing_or_blank_names() -> Result<()> {
	let app = web_server::app(init_test_mm().await?)?;
	for missing in ["E2BR3_APP_NAME", "E2BR3_APP_SHORT_NAME"] {
		for value in [None, Some(" ")] {
			std::env::set_var("E2BR3_APP_NAME", "Qaris");
			std::env::set_var("E2BR3_APP_SHORT_NAME", "Qaris PV");
			match value {
				Some(value) => std::env::set_var(missing, value),
				None => std::env::remove_var(missing),
			}
			let (status, body) = get_json(&app, "/api/app/branding").await?;
			assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body:?}");
			assert_eq!(body["error"]["message"], "CONFIGURATION_ERROR");
			assert!(body.get("data").is_none());
		}
	}
	std::env::remove_var("E2BR3_APP_NAME");
	std::env::remove_var("E2BR3_APP_SHORT_NAME");
	Ok(())
}
