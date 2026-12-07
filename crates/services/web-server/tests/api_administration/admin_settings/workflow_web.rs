use crate::administration_support::request_json;
use crate::common::{
	cookie_header, init_test_mm, insert_user, seed_company_org_with_users,
	seed_org_with_users, system_org_id, system_user_id, Result,
};
use axum::http::StatusCode;
use lib_auth::token::generate_web_token;
use lib_core::ctx::ROLE_SYSTEM_ADMIN;
use serde_json::json;
use serial_test::serial;

#[serial]
#[tokio::test]
async fn system_admin_loads_internal_organization_settings() -> Result<()> {
	let mm = init_test_mm().await?;
	let admin = insert_user(
		&mm,
		system_org_id(),
		ROLE_SYSTEM_ADMIN,
		system_user_id(),
		Some("systempwd"),
	)
	.await?;
	let token = generate_web_token(&admin.email, admin.token_salt)?;
	let cookie = cookie_header(&token.to_string());
	let app = web_server::app(mm).expect("web server configuration");

	let (status, body) =
		request_json(&app, "GET", &cookie, "/api/admin/settings", None).await?;

	assert_eq!(status, StatusCode::OK, "{body:?}");
	assert_eq!(
		body["workflow"]["statuses"][0]["allowed_roles"],
		json!(["sponsor_admin_cro"])
	);
	Ok(())
}

#[serial]
#[tokio::test]
async fn test_workflow_settings_reject_negative_due_days() -> Result<()> {
	let mm = init_test_mm().await?;
	let seed = seed_org_with_users(&mm, "adminpwd", "viewpwd").await?;
	let token = generate_web_token(&seed.admin.email, seed.admin.token_salt)?;
	let cookie = cookie_header(&token.to_string());
	let app = web_server::app(mm).expect("web server configuration");

	let (status, body) = request_json(
		&app,
		"PUT",
		&cookie,
		"/api/admin/settings",
		Some(json!({
			"data": {
				"workflow_enabled": true,
				"workflow": {
					"statuses": [
						{
							"name": "Saved",
							"editable": true,
							"allowed_roles": ["pvs"],
							"due_days": -1
						}
					]
				}
			}
		})),
	)
	.await?;
	assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
	assert!(body.to_string().contains("due_days"), "{body:?}");
	Ok(())
}

#[serial]
#[tokio::test]
async fn test_workflow_settings_reject_unknown_role() -> Result<()> {
	let mm = init_test_mm().await?;
	let seed = seed_org_with_users(&mm, "adminpwd", "viewpwd").await?;
	let token = generate_web_token(&seed.admin.email, seed.admin.token_salt)?;
	let cookie = cookie_header(&token.to_string());
	let app = web_server::app(mm).expect("web server configuration");

	let (status, body) = request_json(
		&app,
		"PUT",
		&cookie,
		"/api/admin/settings",
		Some(json!({
			"data": {
				"workflow_enabled": true,
				"workflow": {
					"statuses": [
						{
							"name": "Saved",
							"editable": true,
							"allowed_roles": ["not_a_real_role"],
							"due_days": 0
						}
					]
				}
			}
		})),
	)
	.await?;
	assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
	assert!(
		body.to_string().contains("unknown role 'not_a_real_role'"),
		"{body:?}"
	);
	Ok(())
}

#[serial]
#[tokio::test]
async fn test_workflow_settings_reject_system_admin_role() -> Result<()> {
	let mm = init_test_mm().await?;
	let seed = seed_org_with_users(&mm, "adminpwd", "viewpwd").await?;
	let token = generate_web_token(&seed.admin.email, seed.admin.token_salt)?;
	let cookie = cookie_header(&token.to_string());
	let app = web_server::app(mm).expect("web server configuration");

	let (status, body) = request_json(
		&app,
		"PUT",
		&cookie,
		"/api/admin/settings",
		Some(json!({
			"data": {
				"workflow_enabled": true,
				"workflow": {
					"statuses": [
						{
							"name": "Saved",
							"editable": true,
							"allowed_roles": ["system_admin"],
							"due_days": 0
						}
					]
				}
			}
		})),
	)
	.await?;
	assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
	assert!(
		body.to_string().contains("unknown role 'system_admin'"),
		"{body:?}"
	);
	Ok(())
}

#[serial]
#[tokio::test]
async fn test_workflow_settings_reject_sponsor_admin_for_wrong_org_type(
) -> Result<()> {
	let mm = init_test_mm().await?;
	let cro = seed_org_with_users(&mm, "adminpwd", "viewpwd").await?;
	let company = seed_company_org_with_users(&mm, "adminpwd", "viewpwd").await?;
	let app = web_server::app(mm).expect("web server configuration");

	for (admin, correct_role, wrong_role) in [
		(&cro.admin, "sponsor_admin_cro", "sponsor_admin_company"),
		(&company.admin, "sponsor_admin_company", "sponsor_admin_cro"),
	] {
		let token = generate_web_token(&admin.email, admin.token_salt)?;
		let cookie = cookie_header(&token.to_string());
		let payload = |role| {
			json!({
				"data": {
					"workflow_enabled": true,
					"workflow": {
						"statuses": [{
							"name": "Saved",
							"editable": true,
							"allowed_roles": [role],
							"due_days": 0
						}]
					}
				}
			})
		};
		let (status, body) = request_json(
			&app,
			"PUT",
			&cookie,
			"/api/admin/settings",
			Some(payload(correct_role)),
		)
		.await?;
		assert_eq!(status, StatusCode::OK, "{body:?}");

		let (status, body) = request_json(
			&app,
			"PUT",
			&cookie,
			"/api/admin/settings",
			Some(payload(wrong_role)),
		)
		.await?;
		assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
		assert!(
			body.to_string()
				.contains(&format!("unknown role '{wrong_role}'")),
			"{body:?}"
		);
	}
	Ok(())
}

#[serial]
#[tokio::test]
async fn test_workflow_settings_allow_empty_roles_as_unrestricted() -> Result<()> {
	let mm = init_test_mm().await?;
	let seed = seed_org_with_users(&mm, "adminpwd", "viewpwd").await?;
	let token = generate_web_token(&seed.admin.email, seed.admin.token_salt)?;
	let cookie = cookie_header(&token.to_string());
	let app = web_server::app(mm).expect("web server configuration");

	let (status, body) = request_json(
		&app,
		"PUT",
		&cookie,
		"/api/admin/settings",
		Some(json!({
			"data": {
				"workflow_enabled": true,
				"workflow": {
					"statuses": [
						{
							"name": "Saved",
							"editable": true,
							"allowed_roles": [],
							"due_days": 0
						}
					]
				}
			}
		})),
	)
	.await?;
	assert_eq!(status, StatusCode::OK, "{body:?}");
	assert_eq!(body["workflow"]["statuses"][0]["allowed_roles"], json!([]));
	Ok(())
}
