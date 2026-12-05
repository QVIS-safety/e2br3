use crate::ctx::Ctx;
use crate::e2b::null_flavor::NullFlavor;
use crate::model::base::base_uuid;
use crate::model::base::DbBmc;
use crate::model::modql_utils::uuid_to_sea_value;
use crate::model::presave_lifecycle::{PresaveKind, PresaveLifecycleService};
use crate::model::store::set_full_context_from_ctx_dbx;
use crate::model::ModelManager;
use crate::model::Result;
use modql::field::{Fields, HasSeaFields};
use modql::filter::{
	FilterNodes, ListOptions, OpValValue, OpValsBool, OpValsString, OpValsValue,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::types::time::OffsetDateTime;
use sqlx::types::Uuid;
use sqlx::FromRow;

#[derive(FilterNodes, Deserialize, Default)]
pub struct PresaveListFilter {
	pub deleted: Option<OpValsBool>,
}

fn clean_presave_text(value: Option<&str>) -> Option<String> {
	value
		.map(str::trim)
		.filter(|value| !value.is_empty())
		.map(str::to_string)
}

pub fn deserialize_patch_option<'de, D, T>(
	deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
	D: serde::Deserializer<'de>,
	T: Deserialize<'de>,
{
	Option::<T>::deserialize(deserializer).map(Some)
}

pub fn deserialize_clearable_text<'de, D>(
	deserializer: D,
) -> std::result::Result<Option<String>, D::Error>
where
	D: serde::Deserializer<'de>,
{
	// Only JSON null may produce the internal clear marker; omitted fields stay untouched.
	match Option::<String>::deserialize(deserializer)? {
		Some(value) if value.trim().is_empty() => Err(serde::de::Error::custom(
			"blank patch values are not allowed; use null to erase a value",
		)),
		Some(value) => Ok(Some(value)),
		None => Ok(Some(String::new())),
	}
}

pub fn deserialize_patch_text<'de, D>(
	deserializer: D,
) -> std::result::Result<Option<Option<String>>, D::Error>
where
	D: serde::Deserializer<'de>,
{
	let value = Option::<String>::deserialize(deserializer)?;
	if value.as_deref().is_some_and(|text| text.trim().is_empty()) {
		return Err(serde::de::Error::custom(
			"blank patch values are not allowed; use null to erase a value",
		));
	}
	Ok(Some(value))
}

#[cfg(test)]
mod explicit_clear_tests {
	use super::*;

	#[derive(Debug, Deserialize)]
	struct Patch {
		#[serde(default, deserialize_with = "deserialize_clearable_text")]
		text: Option<String>,
		#[serde(default, deserialize_with = "deserialize_patch_text")]
		nested: Option<Option<String>>,
	}

	#[test]
	fn presave_patch_rejects_blank_strings() {
		for field in ["text", "nested"] {
			for value in ["", " ", "\t\n"] {
				assert!(serde_json::from_value::<Patch>(serde_json::json!({field: value})).is_err());
			}
		}
	}

	#[test]
	fn presave_patch_distinguishes_missing_null_and_text() -> std::result::Result<(), serde_json::Error> {
		let missing: Patch = serde_json::from_str("{}")?;
		assert_eq!(missing.text, None);
		assert_eq!(missing.nested, None);
		let clear: Patch = serde_json::from_str(r#"{"text":null,"nested":null}"#)?;
		assert_eq!(clear.text.as_deref(), Some(""));
		assert_eq!(clear.nested, Some(None));
		let value: Patch = serde_json::from_str(r#"{"text":" before\nafter ","nested":"value"}"#)?;
		assert_eq!(value.text.as_deref(), Some(" before\nafter "));
		assert_eq!(value.nested, Some(Some("value".to_owned())));
		Ok(())
	}
}

macro_rules! clear_blank_patch_fields {
	($data:expr, [$($field:ident),+ $(,)?]) => {{
		let mut fields = Vec::new();
		$(
			if $data.$field.as_deref().is_some_and(|value| value.trim().is_empty()) {
				$data.$field = None;
				fields.push(stringify!($field));
			}
		)+
		fields
	}};
}

fn patched_text<'a>(
	value: &'a Option<String>,
	current: &'a Option<String>,
	cleared: bool,
) -> Option<&'a str> {
	if cleared {
		None
	} else {
		value.as_deref().or(current.as_deref())
	}
}

fn join_presave_name_parts(parts: &[Option<&str>]) -> String {
	parts
		.iter()
		.filter_map(|value| clean_presave_text(*value))
		.collect::<Vec<_>>()
		.join(" / ")
}

fn narrative_presave_identity(
	case_narrative: Option<&str>,
	additional_information: Option<&str>,
) -> Option<String> {
	let parts = [case_narrative, additional_information];
	let name = join_presave_name_parts(&parts);
	if name.is_empty() {
		None
	} else if name.len() > 80 {
		Some(format!("{}...", name.chars().take(77).collect::<String>()))
	} else {
		Some(name)
	}
}

macro_rules! impl_child_bmc {
	(
		$bmc:ident,
		$model:ty,
		$create:ty,
		$update:ty,
		$table:literal,
		$parent_col:literal,
		[$($text_field:ident),* $(,)?]
		$(, Patch: $patch:expr)?
	) => {
		pub struct $bmc;

		impl DbBmc for $bmc {
			const TABLE: &'static str = $table;
		}

		impl $bmc {
			pub async fn create(
				ctx: &Ctx,
				mm: &ModelManager,
				mut data: $create,
			) -> Result<Uuid> {
				let _ = clear_blank_patch_fields!(data, [$($text_field),*]);
				base_uuid::create::<Self, _>(ctx, mm, data).await
			}

			pub async fn get(
				ctx: &Ctx,
				mm: &ModelManager,
				id: Uuid,
			) -> Result<$model> {
				base_uuid::get::<Self, _>(ctx, mm, id).await
			}

			pub async fn list(
				ctx: &Ctx,
				mm: &ModelManager,
				list_options: Option<ListOptions>,
			) -> Result<Vec<$model>> {
				base_uuid::list::<Self, _, Vec<PresaveListFilter>>(
					ctx,
					mm,
					None,
					list_options,
				)
				.await
			}

			pub async fn update(
				ctx: &Ctx,
				mm: &ModelManager,
				id: Uuid,
				mut data: $update,
			) -> Result<()> {
				let clear_fields = clear_blank_patch_fields!(data, [$($text_field),*]);
				$(let (data, clear_fields) = ($patch)(data, clear_fields);)?
				base_uuid::update_patch::<Self, _>(ctx, mm, id, data, &clear_fields).await
			}

			pub async fn delete(
				ctx: &Ctx,
				mm: &ModelManager,
				id: Uuid,
			) -> Result<()> {
				base_uuid::delete::<Self>(ctx, mm, id).await
			}

			pub async fn list_by_parent(
				ctx: &Ctx,
				mm: &ModelManager,
				parent_id: Uuid,
			) -> Result<Vec<$model>> {
				let dbx = mm.dbx();
				dbx.begin_txn().await?;
				if let Err(err) =
					crate::model::store::set_full_context_from_ctx_dbx(dbx, ctx)
						.await
				{
					dbx.rollback_txn().await?;
					return Err(err);
				}

				let sql = format!(
					"SELECT * FROM {} WHERE {} = $1 ORDER BY sequence_number ASC, id ASC",
					Self::TABLE,
					$parent_col
				);
				let rows = match dbx
					.fetch_all(sqlx::query_as::<_, $model>(&sql).bind(parent_id))
					.await
				{
					Ok(rows) => rows,
					Err(err) => {
						dbx.rollback_txn().await?;
						return Err(err.into());
					}
				};
				dbx.commit_txn().await?;
				Ok(rows)
			}
		}
	};
}

const STUDY_PRESAVE_SPONSOR_STUDY_NUMBER_MAX_LEN: usize = 50;
const STUDY_PRESAVE_REGISTRATION_NUMBER_MAX_LEN: usize = 50;

fn validate_allowed_optional_text(
	entity: &str,
	field: &str,
	value: Option<&str>,
	allowed_values: &[&str],
) -> Result<()> {
	if let Some(value) = value {
		if !allowed_values.contains(&value) {
			return Err(crate::model::Error::Validation {
				message: format!(
					"{entity} field `{field}` must be one of: {}",
					allowed_values.join(", ")
				),
			});
		}
	}
	Ok(())
}

fn validate_optional_text_max_len(
	entity: &str,
	field: &str,
	value: Option<&str>,
	max_len: usize,
) -> Result<()> {
	if let Some(value) = value {
		if value.chars().count() > max_len {
			return Err(crate::model::Error::Validation {
				message: format!(
					"{entity} field `{field}` must be at most {max_len} characters"
				),
			});
		}
	}
	Ok(())
}

fn normalized_text(value: Option<&str>) -> Option<String> {
	value
		.map(str::trim)
		.filter(|value| !value.is_empty())
		.map(|value| value.to_ascii_lowercase())
}

fn require_identity(condition: bool, message: &str) -> Result<()> {
	if condition {
		Ok(())
	} else {
		Err(crate::model::Error::Validation {
			message: message.to_string(),
		})
	}
}

fn duplicate_identity(message: &str) -> crate::model::Error {
	crate::model::Error::Conflict {
		message: message.to_string(),
	}
}

fn relationship_conflict(message: &str) -> crate::model::Error {
	crate::model::Error::Conflict {
		message: message.to_string(),
	}
}

fn validation_error(message: &str) -> crate::model::Error {
	crate::model::Error::Validation {
		message: message.to_string(),
	}
}

fn ensure_parent_update_allowed(
	current_deleted: bool,
	requested_deleted: Option<bool>,
) -> Result<()> {
	if current_deleted && requested_deleted != Some(false) {
		return Err(crate::model::Error::Conflict {
			message: "archived presave must be restored before it can be updated"
				.to_string(),
		});
	}
	Ok(())
}

fn validate_null_flavor_set(
	field: &str,
	value: Option<&str>,
	allowed: &[NullFlavor],
) -> Result<()> {
	let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
		return Ok(());
	};
	let parsed: NullFlavor = value
		.parse()
		.map_err(|err| validation_error(&format!("{field}: {err}")))?;
	if parsed.is_one_of(allowed) {
		Ok(())
	} else {
		Err(validation_error(&format!(
			"{field}: nullFlavor {parsed} is not allowed"
		)))
	}
}

trait IntoOrgScopedCreate {
	type Insert: HasSeaFields;

	fn into_insert(self, organization_id: Uuid) -> Self::Insert;
}

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SenderPresave {
	pub id: Uuid,
	pub organization_id: Uuid,
	pub deleted: bool,
	pub is_default: bool,
	pub sender_type: Option<String>,
	pub organization_name: Option<String>,
	pub organization_name_notation: Option<String>,
	pub street_address: Option<String>,
	pub city: Option<String>,
	pub state: Option<String>,
	pub postcode: Option<String>,
	pub country_code: Option<String>,
	pub telephone: Option<String>,
	pub fax: Option<String>,
	pub email: Option<String>,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SenderPresaveForCreate {
	pub is_default: Option<bool>,
	pub sender_type: Option<String>,
	pub organization_name: Option<String>,
	pub organization_name_notation: Option<String>,
	pub street_address: Option<String>,
	pub city: Option<String>,
	pub state: Option<String>,
	pub postcode: Option<String>,
	pub country_code: Option<String>,
	pub telephone: Option<String>,
	pub fax: Option<String>,
	pub email: Option<String>,
}

#[derive(Fields)]
struct SenderPresaveForInsert {
	organization_id: Uuid,
	is_default: Option<bool>,
	sender_type: Option<String>,
	organization_name: Option<String>,
	organization_name_notation: Option<String>,
	street_address: Option<String>,
	city: Option<String>,
	state: Option<String>,
	postcode: Option<String>,
	country_code: Option<String>,
	telephone: Option<String>,
	fax: Option<String>,
	email: Option<String>,
}

impl IntoOrgScopedCreate for SenderPresaveForCreate {
	type Insert = SenderPresaveForInsert;

	fn into_insert(self, organization_id: Uuid) -> Self::Insert {
		SenderPresaveForInsert {
			organization_id,
			is_default: self.is_default,
			sender_type: self.sender_type,
			organization_name: self.organization_name,
			organization_name_notation: self.organization_name_notation,
			street_address: self.street_address,
			city: self.city,
			state: self.state,
			postcode: self.postcode,
			country_code: self.country_code,
			telephone: self.telephone,
			fax: self.fax,
			email: self.email,
		}
	}
}

#[derive(Default, Fields, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SenderPresaveForUpdate {
	pub deleted: Option<bool>,
	pub is_default: Option<bool>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub sender_type: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub organization_name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub organization_name_notation: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub street_address: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub city: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub state: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub postcode: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub country_code: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub telephone: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub fax: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub email: Option<String>,
}

pub struct SenderPresaveBmc;

impl DbBmc for SenderPresaveBmc {
	const TABLE: &'static str = "sender_presaves";
}

impl SenderPresaveBmc {
	pub async fn create(
		ctx: &Ctx,
		mm: &ModelManager,
		mut data: SenderPresaveForCreate,
	) -> Result<Uuid> {
		let _ = clear_blank_patch_fields!(
			data,
			[
				sender_type,
				organization_name,
				organization_name_notation,
				street_address,
				city,
				state,
				postcode,
				country_code,
				telephone,
				fax,
				email
			]
		);
		Self::ensure_sender_count_allowed(ctx, mm).await?;
		Self::validate_identity(
			data.sender_type.as_deref(),
			data.organization_name.as_deref(),
		)?;
		Self::ensure_unique_identity(
			ctx,
			mm,
			None,
			data.sender_type.as_deref(),
			data.organization_name.as_deref(),
		)
		.await?;
		base_uuid::create::<Self, _>(
			ctx,
			mm,
			data.into_insert(ctx.organization_id()),
		)
		.await
	}

	pub async fn get(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
	) -> Result<SenderPresave> {
		base_uuid::get::<Self, _>(ctx, mm, id).await
	}

	pub async fn list(
		ctx: &Ctx,
		mm: &ModelManager,
		list_options: Option<ListOptions>,
	) -> Result<Vec<SenderPresave>> {
		base_uuid::list::<Self, _, Vec<PresaveListFilter>>(
			ctx,
			mm,
			None,
			list_options,
		)
		.await
	}

	pub async fn update(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
		mut data: SenderPresaveForUpdate,
	) -> Result<()> {
		let clear_fields = clear_blank_patch_fields!(
			data,
			[
				sender_type,
				organization_name,
				organization_name_notation,
				street_address,
				city,
				state,
				postcode,
				country_code,
				telephone,
				fax,
				email
			]
		);
		if data.deleted == Some(true) {
			return Err(validation_error(
				"presave deletion must use lifecycle service",
			));
		}
		let current = Self::get(ctx, mm, id).await?;
		ensure_parent_update_allowed(current.deleted, data.deleted)?;
		let sender_type = patched_text(
			&data.sender_type,
			&current.sender_type,
			clear_fields.contains(&"sender_type"),
		);
		let organization_name = patched_text(
			&data.organization_name,
			&current.organization_name,
			clear_fields.contains(&"organization_name"),
		);
		Self::validate_identity(sender_type, organization_name)?;
		Self::ensure_unique_identity(
			ctx,
			mm,
			Some(id),
			sender_type,
			organization_name,
		)
		.await?;
		base_uuid::update_patch::<Self, _>(ctx, mm, id, data, &clear_fields).await
	}

	pub async fn delete(ctx: &Ctx, mm: &ModelManager, id: Uuid) -> Result<()> {
		PresaveLifecycleService::hard_delete(ctx, mm, PresaveKind::Sender, id).await
	}

	fn validate_identity(
		sender_type: Option<&str>,
		organization_name: Option<&str>,
	) -> Result<()> {
		require_identity(
			normalized_text(sender_type).is_some()
				&& normalized_text(organization_name).is_some(),
			"sender presave requires sender_type and organization_name",
		)
	}

	async fn ensure_sender_count_allowed(
		ctx: &Ctx,
		mm: &ModelManager,
	) -> Result<()> {
		if !ctx.is_company_sponsor_admin() {
			return Ok(());
		}

		let active_sender_count = Self::list(ctx, mm, None)
			.await?
			.into_iter()
			.filter(|row| !row.deleted)
			.count();
		if active_sender_count >= 1 {
			return Err(relationship_conflict(
				"pharmaceutical company sponsor administrators can register only one active sender presave",
			));
		}

		Ok(())
	}

	async fn ensure_unique_identity(
		ctx: &Ctx,
		mm: &ModelManager,
		excluding_id: Option<Uuid>,
		sender_type: Option<&str>,
		organization_name: Option<&str>,
	) -> Result<()> {
		let sender_type = normalized_text(sender_type);
		let organization_name = normalized_text(organization_name);
		let duplicate = Self::list(ctx, mm, None).await?.into_iter().any(|row| {
			!row.deleted
				&& Some(row.id) != excluding_id
				&& normalized_text(row.sender_type.as_deref()) == sender_type
				&& normalized_text(row.organization_name.as_deref())
					== organization_name
		});
		if duplicate {
			Err(duplicate_identity("sender presave duplicate identity"))
		} else {
			Ok(())
		}
	}
}

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
pub struct SenderPresaveGateway {
	pub id: Uuid,
	pub sender_presave_id: Uuid,
	pub sequence_number: i32,
	pub gateway_authority: String,
	pub sender_identifier: Option<String>,
	pub routing_identifier: Option<String>,
	pub cde_sender_identifier: Option<String>,
	pub cdr_sender_identifier: Option<String>,
	pub is_default_for_authority: bool,
	pub deleted: bool,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Fields, Deserialize)]
pub struct SenderPresaveGatewayForCreate {
	pub sender_presave_id: Uuid,
	pub sequence_number: i32,
	pub gateway_authority: String,
	pub sender_identifier: Option<String>,
	pub routing_identifier: Option<String>,
	pub cde_sender_identifier: Option<String>,
	pub cdr_sender_identifier: Option<String>,
	pub is_default_for_authority: Option<bool>,
	pub deleted: Option<bool>,
}

#[derive(Default, Fields, Deserialize)]
pub struct SenderPresaveGatewayForUpdate {
	pub sequence_number: Option<i32>,
	pub gateway_authority: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub sender_identifier: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub routing_identifier: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub cde_sender_identifier: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub cdr_sender_identifier: Option<String>,
	pub is_default_for_authority: Option<bool>,
	pub deleted: Option<bool>,
}

impl_child_bmc!(
	SenderPresaveGatewayBmc,
	SenderPresaveGateway,
	SenderPresaveGatewayForCreate,
	SenderPresaveGatewayForUpdate,
	"sender_presave_gateways",
	"sender_presave_id",
	[
		sender_identifier,
		routing_identifier,
		cde_sender_identifier,
		cdr_sender_identifier
	]
);

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
pub struct SenderPresaveResponsiblePerson {
	pub id: Uuid,
	pub sender_presave_id: Uuid,
	pub sequence_number: i32,
	pub department: Option<String>,
	pub person_title: Option<String>,
	pub person_given_name: Option<String>,
	pub person_middle_name: Option<String>,
	pub person_family_name: Option<String>,
	pub is_default: bool,
	pub deleted: bool,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Fields, Deserialize)]
pub struct SenderPresaveResponsiblePersonForCreate {
	pub sender_presave_id: Uuid,
	pub sequence_number: i32,
	pub department: Option<String>,
	pub person_title: Option<String>,
	pub person_given_name: Option<String>,
	pub person_middle_name: Option<String>,
	pub person_family_name: Option<String>,
	pub is_default: Option<bool>,
	pub deleted: Option<bool>,
}

#[derive(Default, Fields, Deserialize)]
pub struct SenderPresaveResponsiblePersonForUpdate {
	pub sequence_number: Option<i32>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub department: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub person_title: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub person_given_name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub person_middle_name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub person_family_name: Option<String>,
	pub is_default: Option<bool>,
	pub deleted: Option<bool>,
}

impl_child_bmc!(
	SenderPresaveResponsiblePersonBmc,
	SenderPresaveResponsiblePerson,
	SenderPresaveResponsiblePersonForCreate,
	SenderPresaveResponsiblePersonForUpdate,
	"sender_presave_responsible_persons",
	"sender_presave_id",
	[
		department,
		person_title,
		person_given_name,
		person_middle_name,
		person_family_name
	]
);

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiverPresave {
	pub id: Uuid,
	pub organization_id: Uuid,
	pub deleted: bool,
	pub receiver_type: Option<String>,
	pub organization_name: Option<String>,
	pub day_count_rule: Option<String>,
	pub nsae_solicited_day_count: Option<i32>,
	pub nsae_solicited_not_applicable: Option<bool>,
	pub nsae_non_solicited_day_count: Option<i32>,
	pub nsae_non_solicited_not_applicable: Option<bool>,
	pub sae_solicited_day_count: Option<i32>,
	pub sae_solicited_not_applicable: Option<bool>,
	pub sae_non_solicited_day_count: Option<i32>,
	pub sae_non_solicited_not_applicable: Option<bool>,
	pub description: Option<String>,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReceiverPresaveForCreate {
	pub receiver_type: Option<String>,
	pub organization_name: Option<String>,
	pub day_count_rule: Option<String>,
	pub nsae_solicited_day_count: Option<i32>,
	pub nsae_solicited_not_applicable: Option<bool>,
	pub nsae_non_solicited_day_count: Option<i32>,
	pub nsae_non_solicited_not_applicable: Option<bool>,
	pub sae_solicited_day_count: Option<i32>,
	pub sae_solicited_not_applicable: Option<bool>,
	pub sae_non_solicited_day_count: Option<i32>,
	pub sae_non_solicited_not_applicable: Option<bool>,
	pub description: Option<String>,
}

#[derive(Fields)]
struct ReceiverPresaveForInsert {
	organization_id: Uuid,
	receiver_type: Option<String>,
	organization_name: Option<String>,
	day_count_rule: Option<String>,
	nsae_solicited_day_count: Option<i32>,
	nsae_solicited_not_applicable: Option<bool>,
	nsae_non_solicited_day_count: Option<i32>,
	nsae_non_solicited_not_applicable: Option<bool>,
	sae_solicited_day_count: Option<i32>,
	sae_solicited_not_applicable: Option<bool>,
	sae_non_solicited_day_count: Option<i32>,
	sae_non_solicited_not_applicable: Option<bool>,
	description: Option<String>,
}

impl IntoOrgScopedCreate for ReceiverPresaveForCreate {
	type Insert = ReceiverPresaveForInsert;

	fn into_insert(self, organization_id: Uuid) -> Self::Insert {
		ReceiverPresaveForInsert {
			organization_id,
			receiver_type: self.receiver_type,
			organization_name: self.organization_name,
			day_count_rule: self.day_count_rule,
			nsae_solicited_day_count: self.nsae_solicited_day_count,
			nsae_solicited_not_applicable: self.nsae_solicited_not_applicable,
			nsae_non_solicited_day_count: self.nsae_non_solicited_day_count,
			nsae_non_solicited_not_applicable: self
				.nsae_non_solicited_not_applicable,
			sae_solicited_day_count: self.sae_solicited_day_count,
			sae_solicited_not_applicable: self.sae_solicited_not_applicable,
			sae_non_solicited_day_count: self.sae_non_solicited_day_count,
			sae_non_solicited_not_applicable: self.sae_non_solicited_not_applicable,
			description: self.description,
		}
	}
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReceiverPresaveForUpdate {
	pub deleted: Option<bool>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub receiver_type: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub organization_name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub day_count_rule: Option<String>,
	#[serde(default, deserialize_with = "deserialize_patch_option")]
	pub nsae_solicited_day_count: Option<Option<i32>>,
	pub nsae_solicited_not_applicable: Option<bool>,
	#[serde(default, deserialize_with = "deserialize_patch_option")]
	pub nsae_non_solicited_day_count: Option<Option<i32>>,
	pub nsae_non_solicited_not_applicable: Option<bool>,
	#[serde(default, deserialize_with = "deserialize_patch_option")]
	pub sae_solicited_day_count: Option<Option<i32>>,
	pub sae_solicited_not_applicable: Option<bool>,
	#[serde(default, deserialize_with = "deserialize_patch_option")]
	pub sae_non_solicited_day_count: Option<Option<i32>>,
	pub sae_non_solicited_not_applicable: Option<bool>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub description: Option<String>,
}

#[derive(Fields)]
struct ReceiverPresavePatch {
	deleted: Option<bool>,
	receiver_type: Option<String>,
	organization_name: Option<String>,
	day_count_rule: Option<String>,
	nsae_solicited_day_count: Option<i32>,
	nsae_solicited_not_applicable: Option<bool>,
	nsae_non_solicited_day_count: Option<i32>,
	nsae_non_solicited_not_applicable: Option<bool>,
	sae_solicited_day_count: Option<i32>,
	sae_solicited_not_applicable: Option<bool>,
	sae_non_solicited_day_count: Option<i32>,
	sae_non_solicited_not_applicable: Option<bool>,
	description: Option<String>,
}

pub struct ReceiverPresaveBmc;

impl DbBmc for ReceiverPresaveBmc {
	const TABLE: &'static str = "receiver_presaves";
}

impl ReceiverPresaveBmc {
	const RECEIVER_TYPE_ORIGINAL_MANUFACTURER: &'static str =
		"Original Manufacturer";
	const RECEIVER_TYPE_REGULATORY_AUTHORITY: &'static str = "Regulatory Authority";

	pub(crate) async fn create_regulatory_defaults_for_org_in_transaction(
		dbx: &crate::model::store::dbx::Dbx,
		organization_id: Uuid,
		created_by: Uuid,
	) -> Result<()> {
		dbx.execute(
			sqlx::query(
				r#"
				INSERT INTO receiver_presaves (
					organization_id,
					receiver_type,
					organization_name,
					description,
					created_by
				)
				VALUES
					($1, 'Regulatory Authority', 'FDA', 'Default FDA receiver routes', $2),
					($1, 'Regulatory Authority', 'MFDS', 'Default MFDS receiver routes', $2)
				"#,
			)
			.bind(organization_id)
			.bind(created_by),
		)
		.await?;
		dbx.execute(
			sqlx::query(
				r#"
				WITH route_seed (
					organization_name,
					sequence_number,
					authority,
					receiver_label,
					batch_receiver_identifier,
					message_receiver_identifier,
					condition_field_code,
					condition_value_code,
					condition_value_label
				) AS (
					VALUES
						('FDA', 1, 'fda', 'FDA(CDER IND)', 'ZZFDA_PREMKT', 'CDER_IND', 'FDA_REPORT_TYPE', '1', 'CDER IND'),
						('FDA', 2, 'fda', 'FDA(CDER IND-exempt BA/BE)', 'ZZFDA_PREMKT', 'CDER_IND_EXEMPT_BA_BE', 'FDA_REPORT_TYPE', '2', 'CDER IND-exempt BA/BE'),
						('FDA', 3, 'fda', 'FDA(CBER IND)', 'ZZFDA_PREMKT', 'CBER_IND', 'FDA_REPORT_TYPE', '3', 'CBER IND'),
						('FDA', 4, 'fda', 'FDA(Postmarket)', 'ZZFDA', 'CDER', 'FDA_REPORT_TYPE', '4', 'Postmarket'),
						('MFDS', 1, 'mfds', 'MFDS(CT)', 'MFDS-O-CT', 'MFDS-O-CT', 'MFDS_REPORT_TYPE', '1', '임상시험계획의 승인을 받은 자'),
						('MFDS', 2, 'mfds', 'MFDS(CU)', 'MFDS-O-CU', 'MFDS-O-CU', 'MFDS_REPORT_TYPE', '2', '임상시험용의약품의 치료목적 사용승인을 받은 자'),
						('MFDS', 3, 'mfds', 'MFDS(KR)', 'MFDS-O-KR', 'MFDS-O-KR', 'MFDS_REPORT_TYPE', '3', '시판 후 이상사례 국내보고'),
						('MFDS', 4, 'mfds', 'MFDS(FR)', 'MFDS-O-FR', 'MFDS-O-FR', 'MFDS_REPORT_TYPE', '4', '시판 후 이상사례 국외보고'),
						('MFDS', 5, 'mfds', 'MFDS(CF)', 'MFDS-O-CF', 'MFDS-O-CF', 'MFDS_REPORT_TYPE', '5', '임상시험계획의 승인을 받은 자 (국외)')
				)
				INSERT INTO receiver_presave_routes (
					receiver_presave_id,
					sequence_number,
					authority,
					receiver_label,
					batch_receiver_identifier,
					message_receiver_identifier,
					condition_page,
					condition_field_code,
					condition_operator,
					condition_value_code,
					condition_value_label,
					created_by
				)
				SELECT
					receivers.id,
					route_seed.sequence_number,
					route_seed.authority,
					route_seed.receiver_label,
					route_seed.batch_receiver_identifier,
					route_seed.message_receiver_identifier,
					'CI',
					route_seed.condition_field_code,
					'Equal',
					route_seed.condition_value_code,
					route_seed.condition_value_label,
					$2
				FROM route_seed
				JOIN receiver_presaves AS receivers
					ON receivers.organization_id = $1
					AND receivers.organization_name = route_seed.organization_name
					AND receivers.deleted = false
				"#,
			)
			.bind(organization_id)
			.bind(created_by),
		)
		.await?;
		Ok(())
	}

	pub async fn create(
		ctx: &Ctx,
		mm: &ModelManager,
		mut data: ReceiverPresaveForCreate,
	) -> Result<Uuid> {
		let _ = clear_blank_patch_fields!(
			data,
			[
				receiver_type,
				organization_name,
				day_count_rule,
				description
			]
		);
		Self::validate_identity(
			data.receiver_type.as_deref(),
			data.organization_name.as_deref(),
		)?;
		Self::validate_timeline(
			data.nsae_non_solicited_day_count,
			data.nsae_non_solicited_not_applicable,
			data.sae_non_solicited_day_count,
			data.sae_non_solicited_not_applicable,
			data.nsae_solicited_day_count,
			data.nsae_solicited_not_applicable,
			data.sae_solicited_day_count,
			data.sae_solicited_not_applicable,
		)?;
		Self::ensure_unique_identity(
			ctx,
			mm,
			None,
			data.organization_name.as_deref(),
		)
		.await?;
		base_uuid::create::<Self, _>(
			ctx,
			mm,
			data.into_insert(ctx.organization_id()),
		)
		.await
	}

	pub async fn get(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
	) -> Result<ReceiverPresave> {
		base_uuid::get::<Self, _>(ctx, mm, id).await
	}

	pub async fn list(
		ctx: &Ctx,
		mm: &ModelManager,
		list_options: Option<ListOptions>,
	) -> Result<Vec<ReceiverPresave>> {
		base_uuid::list::<Self, _, Vec<PresaveListFilter>>(
			ctx,
			mm,
			None,
			list_options,
		)
		.await
	}

	pub async fn update(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
		mut data: ReceiverPresaveForUpdate,
	) -> Result<()> {
		let mut clear_fields = clear_blank_patch_fields!(
			data,
			[
				receiver_type,
				organization_name,
				day_count_rule,
				description
			]
		);
		if data.deleted == Some(true) {
			return Err(validation_error(
				"presave deletion must use lifecycle service",
			));
		}
		let current = Self::get(ctx, mm, id).await?;
		ensure_parent_update_allowed(current.deleted, data.deleted)?;
		let receiver_type = if clear_fields.contains(&"receiver_type") {
			None
		} else {
			data.receiver_type.as_deref()
		};
		let current_receiver_type = current.receiver_type.as_deref();
		let organization_name = patched_text(
			&data.organization_name,
			&current.organization_name,
			clear_fields.contains(&"organization_name"),
		);
		if clear_fields.contains(&"receiver_type") {
			Self::validate_identity(None, organization_name)?;
		} else {
			Self::validate_update_identity(
				receiver_type,
				current_receiver_type,
				organization_name,
			)?;
		}
		let clear_nsae_non_solicited_day_count =
			matches!(data.nsae_non_solicited_day_count, Some(None))
				|| data.nsae_non_solicited_not_applicable == Some(true);
		let clear_sae_non_solicited_day_count =
			matches!(data.sae_non_solicited_day_count, Some(None))
				|| data.sae_non_solicited_not_applicable == Some(true);
		let clear_nsae_solicited_day_count =
			matches!(data.nsae_solicited_day_count, Some(None))
				|| data.nsae_solicited_not_applicable == Some(true);
		let clear_sae_solicited_day_count =
			matches!(data.sae_solicited_day_count, Some(None))
				|| data.sae_solicited_not_applicable == Some(true);
		for (clear, field) in [
			(
				clear_nsae_non_solicited_day_count,
				"nsae_non_solicited_day_count",
			),
			(
				clear_sae_non_solicited_day_count,
				"sae_non_solicited_day_count",
			),
			(clear_nsae_solicited_day_count, "nsae_solicited_day_count"),
			(clear_sae_solicited_day_count, "sae_solicited_day_count"),
		] {
			if clear {
				clear_fields.push(field);
			}
		}
		Self::validate_timeline(
			if clear_nsae_non_solicited_day_count {
				None
			} else {
				data.nsae_non_solicited_day_count
					.flatten()
					.or(current.nsae_non_solicited_day_count)
			},
			data.nsae_non_solicited_not_applicable
				.or(current.nsae_non_solicited_not_applicable),
			if clear_sae_non_solicited_day_count {
				None
			} else {
				data.sae_non_solicited_day_count
					.flatten()
					.or(current.sae_non_solicited_day_count)
			},
			data.sae_non_solicited_not_applicable
				.or(current.sae_non_solicited_not_applicable),
			if clear_nsae_solicited_day_count {
				None
			} else {
				data.nsae_solicited_day_count
					.flatten()
					.or(current.nsae_solicited_day_count)
			},
			data.nsae_solicited_not_applicable
				.or(current.nsae_solicited_not_applicable),
			if clear_sae_solicited_day_count {
				None
			} else {
				data.sae_solicited_day_count
					.flatten()
					.or(current.sae_solicited_day_count)
			},
			data.sae_solicited_not_applicable
				.or(current.sae_solicited_not_applicable),
		)?;
		Self::ensure_unique_identity(ctx, mm, Some(id), organization_name).await?;
		let data = ReceiverPresavePatch {
			deleted: data.deleted,
			receiver_type: data.receiver_type,
			organization_name: data.organization_name,
			day_count_rule: data.day_count_rule,
			nsae_solicited_day_count: if clear_nsae_solicited_day_count {
				None
			} else {
				data.nsae_solicited_day_count.flatten()
			},
			nsae_solicited_not_applicable: data.nsae_solicited_not_applicable,
			nsae_non_solicited_day_count: if clear_nsae_non_solicited_day_count {
				None
			} else {
				data.nsae_non_solicited_day_count.flatten()
			},
			nsae_non_solicited_not_applicable: data
				.nsae_non_solicited_not_applicable,
			sae_solicited_day_count: if clear_sae_solicited_day_count {
				None
			} else {
				data.sae_solicited_day_count.flatten()
			},
			sae_solicited_not_applicable: data.sae_solicited_not_applicable,
			sae_non_solicited_day_count: if clear_sae_non_solicited_day_count {
				None
			} else {
				data.sae_non_solicited_day_count.flatten()
			},
			sae_non_solicited_not_applicable: data.sae_non_solicited_not_applicable,
			description: data.description,
		};
		base_uuid::update_patch::<Self, _>(ctx, mm, id, data, &clear_fields).await?;
		Ok(())
	}

	pub async fn delete(ctx: &Ctx, mm: &ModelManager, id: Uuid) -> Result<()> {
		PresaveLifecycleService::hard_delete(ctx, mm, PresaveKind::Receiver, id)
			.await
	}

	fn validate_identity(
		receiver_type: Option<&str>,
		organization_name: Option<&str>,
	) -> Result<()> {
		require_identity(
			normalized_text(receiver_type).is_some()
				&& normalized_text(organization_name).is_some(),
			"receiver presave requires receiver_type and organization_name",
		)?;
		match receiver_type.map(str::trim) {
			Some(Self::RECEIVER_TYPE_REGULATORY_AUTHORITY)
			| Some(Self::RECEIVER_TYPE_ORIGINAL_MANUFACTURER) => Ok(()),
			_ => Err(validation_error(
				"receiver_type must be Regulatory Authority or Original Manufacturer",
			)),
		}
	}

	fn validate_update_identity(
		receiver_type: Option<&str>,
		current_receiver_type: Option<&str>,
		organization_name: Option<&str>,
	) -> Result<()> {
		let effective_receiver_type = receiver_type.or(current_receiver_type);
		if Self::is_unchanged_legacy_receiver_type(
			receiver_type,
			current_receiver_type,
		) {
			require_identity(
				normalized_text(effective_receiver_type).is_some()
					&& normalized_text(organization_name).is_some(),
				"receiver presave requires receiver_type and organization_name",
			)?;
			return Ok(());
		}
		Self::validate_identity(effective_receiver_type, organization_name)
	}

	fn is_unchanged_legacy_receiver_type(
		receiver_type: Option<&str>,
		current_receiver_type: Option<&str>,
	) -> bool {
		let Some(current_receiver_type) = current_receiver_type.map(str::trim)
		else {
			return false;
		};
		if !Self::is_legacy_receiver_type_code(current_receiver_type) {
			return false;
		}
		match receiver_type.map(str::trim) {
			Some(receiver_type) => receiver_type == current_receiver_type,
			None => true,
		}
	}

	fn is_legacy_receiver_type_code(receiver_type: &str) -> bool {
		matches!(receiver_type, "1" | "2" | "3" | "4" | "5" | "6")
	}

	fn validate_timeline_category(
		label: &str,
		day_count: Option<i32>,
		not_applicable: Option<bool>,
	) -> Result<()> {
		if day_count.is_some_and(|value| value < 0) {
			return Err(validation_error(&format!(
				"{label} day count must be zero or greater"
			)));
		}
		if day_count.is_some() && not_applicable == Some(true) {
			return Err(validation_error(&format!(
				"{label} cannot have both day count and Not Applicable"
			)));
		}
		Ok(())
	}

	fn validate_timeline(
		nsae_spontaneous_day_count: Option<i32>,
		nsae_spontaneous_not_applicable: Option<bool>,
		sae_spontaneous_day_count: Option<i32>,
		sae_spontaneous_not_applicable: Option<bool>,
		nsae_solicited_day_count: Option<i32>,
		nsae_solicited_not_applicable: Option<bool>,
		sae_solicited_day_count: Option<i32>,
		sae_solicited_not_applicable: Option<bool>,
	) -> Result<()> {
		Self::validate_timeline_category(
			"Non-SAE Spontaneous",
			nsae_spontaneous_day_count,
			nsae_spontaneous_not_applicable,
		)?;
		Self::validate_timeline_category(
			"SAE Spontaneous",
			sae_spontaneous_day_count,
			sae_spontaneous_not_applicable,
		)?;
		Self::validate_timeline_category(
			"Non-SAE Solicited",
			nsae_solicited_day_count,
			nsae_solicited_not_applicable,
		)?;
		Self::validate_timeline_category(
			"SAE Solicited",
			sae_solicited_day_count,
			sae_solicited_not_applicable,
		)
	}

	async fn ensure_unique_identity(
		ctx: &Ctx,
		mm: &ModelManager,
		excluding_id: Option<Uuid>,
		organization_name: Option<&str>,
	) -> Result<()> {
		let organization_name = normalized_text(organization_name);
		let duplicate = Self::list(ctx, mm, None).await?.into_iter().any(|row| {
			!row.deleted
				&& Some(row.id) != excluding_id
				&& normalized_text(row.organization_name.as_deref())
					== organization_name
		});
		if duplicate {
			Err(duplicate_identity("receiver presave duplicate identity"))
		} else {
			Ok(())
		}
	}
}

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
pub struct ReceiverPresaveConsignee {
	pub id: Uuid,
	pub receiver_presave_id: Uuid,
	pub sequence_number: i32,
	pub name: Option<String>,
	pub phone: Option<String>,
	pub email: Option<String>,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Fields, Deserialize)]
pub struct ReceiverPresaveConsigneeForCreate {
	pub receiver_presave_id: Uuid,
	pub sequence_number: i32,
	pub name: Option<String>,
	pub phone: Option<String>,
	pub email: Option<String>,
}

#[derive(Default, Fields, Deserialize)]
pub struct ReceiverPresaveConsigneeForUpdate {
	pub sequence_number: Option<i32>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub phone: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub email: Option<String>,
}

impl_child_bmc!(
	ReceiverPresaveConsigneeBmc,
	ReceiverPresaveConsignee,
	ReceiverPresaveConsigneeForCreate,
	ReceiverPresaveConsigneeForUpdate,
	"receiver_presave_consignees",
	"receiver_presave_id",
	[name, phone, email]
);

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
pub struct ReceiverPresaveRoute {
	pub id: Uuid,
	pub receiver_presave_id: Uuid,
	pub sequence_number: i32,
	pub authority: String,
	pub receiver_label: String,
	pub batch_receiver_identifier: Option<String>,
	pub message_receiver_identifier: String,
	pub condition_page: String,
	pub condition_field_code: String,
	pub condition_operator: String,
	pub condition_value_code: String,
	pub condition_value_label: String,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Fields, Deserialize)]
pub struct ReceiverPresaveRouteForCreate {
	pub receiver_presave_id: Uuid,
	pub sequence_number: i32,
	pub authority: String,
	pub receiver_label: String,
	pub batch_receiver_identifier: Option<String>,
	pub message_receiver_identifier: String,
	pub condition_page: String,
	pub condition_field_code: String,
	pub condition_operator: String,
	pub condition_value_code: String,
	pub condition_value_label: String,
}

#[derive(Default, Fields, Deserialize)]
pub struct ReceiverPresaveRouteForUpdate {
	pub sequence_number: Option<i32>,
	pub authority: Option<String>,
	pub receiver_label: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub batch_receiver_identifier: Option<String>,
	pub message_receiver_identifier: Option<String>,
	pub condition_page: Option<String>,
	pub condition_field_code: Option<String>,
	pub condition_operator: Option<String>,
	pub condition_value_code: Option<String>,
	pub condition_value_label: Option<String>,
}

impl_child_bmc!(
	ReceiverPresaveRouteBmc,
	ReceiverPresaveRoute,
	ReceiverPresaveRouteForCreate,
	ReceiverPresaveRouteForUpdate,
	"receiver_presave_routes",
	"receiver_presave_id",
	[batch_receiver_identifier]
);

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
pub struct ProductPresave {
	pub id: Uuid,
	pub organization_id: Uuid,
	pub deleted: bool,
	pub sender_presave_id: Option<Uuid>,
	pub receiver_presave_id: Option<Uuid>,
	pub product_id: Option<String>,
	pub medicinal_product: Option<String>,
	pub medicinal_product_notation: Option<String>,
	#[serde(rename = "preApprovalIpName")]
	pub preapproval_ip_name: Option<String>,
	#[serde(rename = "drugBrandName")]
	pub brand_name: Option<String>,
	pub original_manufacturer: Option<String>,
	pub product_description: Option<String>,
	pub mpid: Option<String>,
	#[serde(rename = "mpidVersion")]
	pub mpid_version: Option<String>,
	pub mfds_mpid: Option<String>,
	pub mfds_mpid_version: Option<String>,
	pub phpid: Option<String>,
	#[serde(rename = "phpidVersion")]
	pub phpid_version: Option<String>,
	pub investigational_product_blinded: Option<bool>,
	pub obtain_drug_country: Option<String>,
	pub drug_authorization_number: Option<String>,
	pub drug_authorization_country: Option<String>,
	pub drug_authorization_holder: Option<String>,
	pub holder_applicant_name_notation: Option<String>,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProductPresaveForCreate {
	pub sender_presave_id: Option<Uuid>,
	pub receiver_presave_id: Option<Uuid>,
	pub product_id: Option<String>,
	pub medicinal_product: Option<String>,
	pub medicinal_product_notation: Option<String>,
	#[serde(rename = "preApprovalIpName")]
	pub preapproval_ip_name: Option<String>,
	#[serde(rename = "drugBrandName")]
	pub brand_name: Option<String>,
	pub original_manufacturer: Option<String>,
	pub product_description: Option<String>,
	pub mpid: Option<String>,
	#[serde(rename = "mpidVersion")]
	pub mpid_version: Option<String>,
	pub mfds_mpid: Option<String>,
	pub mfds_mpid_version: Option<String>,
	pub phpid: Option<String>,
	#[serde(rename = "phpidVersion")]
	pub phpid_version: Option<String>,
	pub investigational_product_blinded: Option<bool>,
	pub obtain_drug_country: Option<String>,
	pub drug_authorization_number: Option<String>,
	pub drug_authorization_country: Option<String>,
	pub drug_authorization_holder: Option<String>,
	pub holder_applicant_name_notation: Option<String>,
}

#[derive(Fields)]
struct ProductPresaveForInsert {
	organization_id: Uuid,
	sender_presave_id: Option<Uuid>,
	receiver_presave_id: Option<Uuid>,
	product_id: Option<String>,
	medicinal_product: Option<String>,
	medicinal_product_notation: Option<String>,
	preapproval_ip_name: Option<String>,
	brand_name: Option<String>,
	original_manufacturer: Option<String>,
	product_description: Option<String>,
	mpid: Option<String>,
	mpid_version: Option<String>,
	mfds_mpid: Option<String>,
	mfds_mpid_version: Option<String>,
	phpid: Option<String>,
	phpid_version: Option<String>,
	investigational_product_blinded: Option<bool>,
	obtain_drug_country: Option<String>,
	drug_authorization_number: Option<String>,
	drug_authorization_country: Option<String>,
	drug_authorization_holder: Option<String>,
	holder_applicant_name_notation: Option<String>,
}

impl IntoOrgScopedCreate for ProductPresaveForCreate {
	type Insert = ProductPresaveForInsert;

	fn into_insert(self, organization_id: Uuid) -> Self::Insert {
		ProductPresaveForInsert {
			organization_id,
			sender_presave_id: self.sender_presave_id,
			receiver_presave_id: self.receiver_presave_id,
			product_id: self.product_id,
			medicinal_product: self.medicinal_product,
			medicinal_product_notation: self.medicinal_product_notation,
			preapproval_ip_name: self.preapproval_ip_name,
			brand_name: self.brand_name,
			original_manufacturer: self.original_manufacturer,
			product_description: self.product_description,
			mpid: self.mpid,
			mpid_version: self.mpid_version,
			mfds_mpid: self.mfds_mpid,
			mfds_mpid_version: self.mfds_mpid_version,
			phpid: self.phpid,
			phpid_version: self.phpid_version,
			investigational_product_blinded: self.investigational_product_blinded,
			obtain_drug_country: self.obtain_drug_country,
			drug_authorization_number: self.drug_authorization_number,
			drug_authorization_country: self.drug_authorization_country,
			drug_authorization_holder: self.drug_authorization_holder,
			holder_applicant_name_notation: self.holder_applicant_name_notation,
		}
	}
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProductPresaveForUpdate {
	pub deleted: Option<bool>,
	pub sender_presave_id: Option<Uuid>,
	#[serde(default, deserialize_with = "deserialize_patch_option")]
	pub receiver_presave_id: Option<Option<Uuid>>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub product_id: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub medicinal_product: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub medicinal_product_notation: Option<String>,
	#[serde(rename = "preApprovalIpName")]
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub preapproval_ip_name: Option<String>,
	#[serde(rename = "drugBrandName")]
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub brand_name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub original_manufacturer: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub product_description: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub mpid: Option<String>,
	#[serde(rename = "mpidVersion")]
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub mpid_version: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub mfds_mpid: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub mfds_mpid_version: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub phpid: Option<String>,
	#[serde(rename = "phpidVersion")]
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub phpid_version: Option<String>,
	#[serde(default, deserialize_with = "deserialize_patch_option")]
	pub investigational_product_blinded: Option<Option<bool>>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub obtain_drug_country: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub drug_authorization_number: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub drug_authorization_country: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub drug_authorization_holder: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub holder_applicant_name_notation: Option<String>,
}

#[derive(Fields)]
struct ProductPresavePatch {
	deleted: Option<bool>,
	sender_presave_id: Option<Uuid>,
	receiver_presave_id: Option<Uuid>,
	product_id: Option<String>,
	medicinal_product: Option<String>,
	medicinal_product_notation: Option<String>,
	preapproval_ip_name: Option<String>,
	brand_name: Option<String>,
	original_manufacturer: Option<String>,
	product_description: Option<String>,
	mpid: Option<String>,
	mpid_version: Option<String>,
	mfds_mpid: Option<String>,
	mfds_mpid_version: Option<String>,
	phpid: Option<String>,
	phpid_version: Option<String>,
	investigational_product_blinded: Option<bool>,
	obtain_drug_country: Option<String>,
	drug_authorization_number: Option<String>,
	drug_authorization_country: Option<String>,
	drug_authorization_holder: Option<String>,
	holder_applicant_name_notation: Option<String>,
}

pub struct ProductPresaveBmc;

impl DbBmc for ProductPresaveBmc {
	const TABLE: &'static str = "product_presaves";
}

impl ProductPresaveBmc {
	pub async fn create(
		ctx: &Ctx,
		mm: &ModelManager,
		mut data: ProductPresaveForCreate,
	) -> Result<Uuid> {
		let _ = clear_blank_patch_fields!(
			data,
			[
				product_id,
				medicinal_product,
				medicinal_product_notation,
				preapproval_ip_name,
				brand_name,
				original_manufacturer,
				product_description,
				mpid,
				mpid_version,
				mfds_mpid,
				mfds_mpid_version,
				phpid,
				phpid_version,
				obtain_drug_country,
				drug_authorization_number,
				drug_authorization_country,
				drug_authorization_holder,
				holder_applicant_name_notation
			]
		);
		Self::ensure_sender_assignment_allowed(ctx, mm, data.sender_presave_id)
			.await?;
		Self::ensure_receiver_assignment_allowed(ctx, mm, data.receiver_presave_id)
			.await?;
		Self::validate_identity(
			data.sender_presave_id,
			data.product_id.as_deref(),
			data.preapproval_ip_name.as_deref(),
		)?;
		Self::ensure_unique_identity(
			ctx,
			mm,
			None,
			data.sender_presave_id,
			data.product_id.as_deref(),
			data.preapproval_ip_name.as_deref(),
		)
		.await?;
		base_uuid::create::<Self, _>(
			ctx,
			mm,
			data.into_insert(ctx.organization_id()),
		)
		.await
	}

	pub async fn get(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
	) -> Result<ProductPresave> {
		base_uuid::get::<Self, _>(ctx, mm, id).await
	}

	pub async fn list(
		ctx: &Ctx,
		mm: &ModelManager,
		list_options: Option<ListOptions>,
	) -> Result<Vec<ProductPresave>> {
		base_uuid::list::<Self, _, Vec<PresaveListFilter>>(
			ctx,
			mm,
			None,
			list_options,
		)
		.await
	}

	pub async fn list_by_product_and_sender(
		ctx: &Ctx,
		mm: &ModelManager,
		product_id: &str,
		sender_presave_id: Uuid,
	) -> Result<Vec<ProductPresave>> {
		#[derive(FilterNodes)]
		struct ProductFilter {
			product_id: Option<OpValsString>,
			#[modql(to_sea_value_fn = "uuid_to_sea_value")]
			organization_id: Option<OpValsValue>,
			#[modql(to_sea_value_fn = "uuid_to_sea_value")]
			sender_presave_id: Option<OpValsValue>,
			deleted: Option<OpValsBool>,
		}
		base_uuid::list::<Self, _, _>(
			ctx,
			mm,
			Some(vec![ProductFilter {
				product_id: Some(product_id.into()),
				sender_presave_id: Some(OpValsValue::from(vec![OpValValue::Eq(
					serde_json::json!(sender_presave_id),
				)])),
				organization_id: Some(OpValsValue::from(vec![OpValValue::Eq(
					serde_json::json!(ctx.organization_id()),
				)])),
				deleted: Some(false.into()),
			}]),
			None,
		)
		.await
	}

	pub async fn update(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
		mut data: ProductPresaveForUpdate,
	) -> Result<()> {
		let mut clear_fields = clear_blank_patch_fields!(
			data,
			[
				product_id,
				medicinal_product,
				medicinal_product_notation,
				preapproval_ip_name,
				brand_name,
				original_manufacturer,
				product_description,
				mpid,
				mpid_version,
				mfds_mpid,
				mfds_mpid_version,
				phpid,
				phpid_version,
				obtain_drug_country,
				drug_authorization_number,
				drug_authorization_country,
				drug_authorization_holder,
				holder_applicant_name_notation
			]
		);
		if matches!(data.receiver_presave_id, Some(None)) {
			clear_fields.push("receiver_presave_id");
		}
		if matches!(data.investigational_product_blinded, Some(None)) {
			clear_fields.push("investigational_product_blinded");
		}
		if data.deleted == Some(true) {
			return Err(validation_error(
				"presave deletion must use lifecycle service",
			));
		}
		let current = Self::get(ctx, mm, id).await?;
		ensure_parent_update_allowed(current.deleted, data.deleted)?;
		Self::ensure_sender_assignment_allowed(ctx, mm, data.sender_presave_id)
			.await?;
		Self::ensure_receiver_assignment_allowed(
			ctx,
			mm,
			data.receiver_presave_id.flatten(),
		)
		.await?;
		{
			let sender_presave_id =
				data.sender_presave_id.or(current.sender_presave_id);
			let product_id = patched_text(
				&data.product_id,
				&current.product_id,
				clear_fields.contains(&"product_id"),
			);
			let preapproval_ip_name = patched_text(
				&data.preapproval_ip_name,
				&current.preapproval_ip_name,
				clear_fields.contains(&"preapproval_ip_name"),
			);
			Self::validate_identity(
				sender_presave_id,
				product_id,
				preapproval_ip_name,
			)?;
			Self::ensure_unique_identity(
				ctx,
				mm,
				Some(id),
				sender_presave_id,
				product_id,
				preapproval_ip_name,
			)
			.await?;
		}
		let data = ProductPresavePatch {
			deleted: data.deleted,
			sender_presave_id: data.sender_presave_id,
			receiver_presave_id: data.receiver_presave_id.flatten(),
			product_id: data.product_id,
			medicinal_product: data.medicinal_product,
			medicinal_product_notation: data.medicinal_product_notation,
			preapproval_ip_name: data.preapproval_ip_name,
			brand_name: data.brand_name,
			original_manufacturer: data.original_manufacturer,
			product_description: data.product_description,
			mpid: data.mpid,
			mpid_version: data.mpid_version,
			mfds_mpid: data.mfds_mpid,
			mfds_mpid_version: data.mfds_mpid_version,
			phpid: data.phpid,
			phpid_version: data.phpid_version,
			investigational_product_blinded: data
				.investigational_product_blinded
				.flatten(),
			obtain_drug_country: data.obtain_drug_country,
			drug_authorization_number: data.drug_authorization_number,
			drug_authorization_country: data.drug_authorization_country,
			drug_authorization_holder: data.drug_authorization_holder,
			holder_applicant_name_notation: data.holder_applicant_name_notation,
		};
		base_uuid::update_patch::<Self, _>(ctx, mm, id, data, &clear_fields).await
	}

	pub async fn delete(ctx: &Ctx, mm: &ModelManager, id: Uuid) -> Result<()> {
		PresaveLifecycleService::hard_delete(ctx, mm, PresaveKind::Product, id).await
	}

	fn validate_identity(
		sender_presave_id: Option<Uuid>,
		product_id: Option<&str>,
		preapproval_ip_name: Option<&str>,
	) -> Result<()> {
		require_identity(
			sender_presave_id.is_some()
				&& (normalized_text(product_id).is_some()
					|| normalized_text(preapproval_ip_name).is_some()),
			"product presave requires sender_presave_id and product_id or preapproval_ip_name",
		)
	}

	async fn ensure_sender_assignment_allowed(
		ctx: &Ctx,
		mm: &ModelManager,
		sender_presave_id: Option<Uuid>,
	) -> Result<()> {
		if let Some(sender_presave_id) = sender_presave_id {
			let sender = SenderPresaveBmc::get(ctx, mm, sender_presave_id)
				.await
				.map_err(|_| {
					relationship_conflict(
						"product sender presave must belong to the active organization",
					)
				})?;
			if sender.deleted || sender.organization_id != ctx.organization_id() {
				return Err(relationship_conflict(
					"product sender presave must belong to the active organization",
				));
			}
		}

		Ok(())
	}

	async fn ensure_receiver_assignment_allowed(
		ctx: &Ctx,
		mm: &ModelManager,
		receiver_presave_id: Option<Uuid>,
	) -> Result<()> {
		let Some(receiver_id) = receiver_presave_id else {
			return Ok(());
		};
		let receiver = ReceiverPresaveBmc::get(ctx, mm, receiver_id)
			.await
			.map_err(|_| {
				relationship_conflict(
					"product requires an active receiver presave in the same organization",
				)
			})?;
		if receiver.deleted || receiver.organization_id != ctx.organization_id() {
			return Err(relationship_conflict(
				"product requires an active receiver presave in the same organization",
			));
		}
		Ok(())
	}

	async fn ensure_unique_identity(
		ctx: &Ctx,
		mm: &ModelManager,
		excluding_id: Option<Uuid>,
		sender_presave_id: Option<Uuid>,
		product_id: Option<&str>,
		preapproval_ip_name: Option<&str>,
	) -> Result<()> {
		let product_id = normalized_text(product_id);
		let preapproval_ip_name = normalized_text(preapproval_ip_name);
		let duplicate = Self::list(ctx, mm, None).await?.into_iter().any(|row| {
			!row.deleted
				&& Some(row.id) != excluding_id
				&& row.sender_presave_id == sender_presave_id
				&& ((product_id.is_some()
					&& normalized_text(row.product_id.as_deref()) == product_id)
					|| (preapproval_ip_name.is_some()
						&& normalized_text(row.preapproval_ip_name.as_deref())
							== preapproval_ip_name))
		});
		if duplicate {
			Err(duplicate_identity("product presave duplicate identity"))
		} else {
			Ok(())
		}
	}
}

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
pub struct ProductPresaveActiveSubstance {
	pub id: Uuid,
	pub product_presave_id: Uuid,
	pub sequence_number: i32,
	pub substance_name: Option<String>,
	pub substance_termid_version: Option<String>,
	pub substance_termid: Option<String>,
	pub mfds_version: Option<String>,
	pub mfds_id: Option<String>,
	pub strength_value: Option<Decimal>,
	pub strength_unit: Option<String>,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Fields, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProductPresaveActiveSubstanceForCreate {
	pub product_presave_id: Uuid,
	pub sequence_number: i32,
	pub substance_name: Option<String>,
	pub substance_termid_version: Option<String>,
	pub substance_termid: Option<String>,
	pub mfds_version: Option<String>,
	pub mfds_id: Option<String>,
	pub strength_value: Option<Decimal>,
	pub strength_unit: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProductPresaveActiveSubstanceForUpdate {
	pub sequence_number: Option<i32>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub substance_name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub substance_termid_version: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub substance_termid: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub mfds_version: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub mfds_id: Option<String>,
	#[serde(default, deserialize_with = "deserialize_patch_option")]
	pub strength_value: Option<Option<Decimal>>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub strength_unit: Option<String>,
}

#[derive(Fields)]
struct ProductPresaveActiveSubstancePatch {
	sequence_number: Option<i32>,
	substance_name: Option<String>,
	substance_termid_version: Option<String>,
	substance_termid: Option<String>,
	mfds_version: Option<String>,
	mfds_id: Option<String>,
	strength_value: Option<Decimal>,
	strength_unit: Option<String>,
}

impl_child_bmc!(
	ProductPresaveActiveSubstanceBmc,
	ProductPresaveActiveSubstance,
	ProductPresaveActiveSubstanceForCreate,
	ProductPresaveActiveSubstanceForUpdate,
	"product_presave_active_substances",
	"product_presave_id",
	[
		substance_name,
		substance_termid_version,
		substance_termid,
		mfds_version,
		mfds_id,
		strength_unit
	],
	Patch: |data: ProductPresaveActiveSubstanceForUpdate,
			mut clear_fields: Vec<&'static str>| {
		if matches!(data.strength_value, Some(None)) {
			clear_fields.push("strength_value");
		}
		(
			ProductPresaveActiveSubstancePatch {
				sequence_number: data.sequence_number,
				substance_name: data.substance_name,
				substance_termid_version: data.substance_termid_version,
				substance_termid: data.substance_termid,
				mfds_version: data.mfds_version,
				mfds_id: data.mfds_id,
				strength_value: data.strength_value.flatten(),
				strength_unit: data.strength_unit,
			},
			clear_fields,
		)
	}
);

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReporterPresave {
	pub id: Uuid,
	pub organization_id: Uuid,
	pub deleted: bool,
	pub reporter_title: Option<String>,
	pub reporter_title_null_flavor: Option<String>,
	pub reporter_given_name: Option<String>,
	pub reporter_given_name_null_flavor: Option<String>,
	pub reporter_middle_name: Option<String>,
	pub reporter_middle_name_null_flavor: Option<String>,
	pub reporter_family_name: Option<String>,
	pub reporter_family_name_null_flavor: Option<String>,
	pub organization: Option<String>,
	pub organization_null_flavor: Option<String>,
	pub department: Option<String>,
	pub department_null_flavor: Option<String>,
	pub street: Option<String>,
	pub street_null_flavor: Option<String>,
	pub city: Option<String>,
	pub city_null_flavor: Option<String>,
	pub state: Option<String>,
	pub state_null_flavor: Option<String>,
	pub postcode: Option<String>,
	pub postcode_null_flavor: Option<String>,
	pub telephone: Option<String>,
	pub telephone_null_flavor: Option<String>,
	pub reporter_email: Option<String>,
	pub reporter_email_null_flavor: Option<String>,
	pub country_code: Option<String>,
	pub qualification: Option<String>,
	// MFDS.C.2.r.4.KR.1 - Other health professional type
	pub qualification_kr1: Option<String>,
	pub primary_source_regulatory: Option<String>,
	pub qualification_null_flavor: Option<String>,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReporterPresaveForCreate {
	pub reporter_title: Option<String>,
	pub reporter_title_null_flavor: Option<String>,
	pub reporter_given_name: Option<String>,
	pub reporter_given_name_null_flavor: Option<String>,
	pub reporter_middle_name: Option<String>,
	pub reporter_middle_name_null_flavor: Option<String>,
	pub reporter_family_name: Option<String>,
	pub reporter_family_name_null_flavor: Option<String>,
	pub organization: Option<String>,
	pub organization_null_flavor: Option<String>,
	pub department: Option<String>,
	pub department_null_flavor: Option<String>,
	pub street: Option<String>,
	pub street_null_flavor: Option<String>,
	pub city: Option<String>,
	pub city_null_flavor: Option<String>,
	pub state: Option<String>,
	pub state_null_flavor: Option<String>,
	pub postcode: Option<String>,
	pub postcode_null_flavor: Option<String>,
	pub telephone: Option<String>,
	pub telephone_null_flavor: Option<String>,
	pub reporter_email: Option<String>,
	pub reporter_email_null_flavor: Option<String>,
	pub country_code: Option<String>,
	pub qualification: Option<String>,
	// MFDS.C.2.r.4.KR.1 - Other health professional type
	pub qualification_kr1: Option<String>,
	pub primary_source_regulatory: Option<String>,
	pub qualification_null_flavor: Option<String>,
}

#[derive(Fields)]
struct ReporterPresaveForInsert {
	organization_id: Uuid,
	reporter_title: Option<String>,
	reporter_title_null_flavor: Option<String>,
	reporter_given_name: Option<String>,
	reporter_given_name_null_flavor: Option<String>,
	reporter_middle_name: Option<String>,
	reporter_middle_name_null_flavor: Option<String>,
	reporter_family_name: Option<String>,
	reporter_family_name_null_flavor: Option<String>,
	organization: Option<String>,
	organization_null_flavor: Option<String>,
	department: Option<String>,
	department_null_flavor: Option<String>,
	street: Option<String>,
	street_null_flavor: Option<String>,
	city: Option<String>,
	city_null_flavor: Option<String>,
	state: Option<String>,
	state_null_flavor: Option<String>,
	postcode: Option<String>,
	postcode_null_flavor: Option<String>,
	telephone: Option<String>,
	telephone_null_flavor: Option<String>,
	reporter_email: Option<String>,
	reporter_email_null_flavor: Option<String>,
	country_code: Option<String>,
	qualification: Option<String>,
	qualification_kr1: Option<String>,
	primary_source_regulatory: Option<String>,
	qualification_null_flavor: Option<String>,
}

impl IntoOrgScopedCreate for ReporterPresaveForCreate {
	type Insert = ReporterPresaveForInsert;

	fn into_insert(self, organization_id: Uuid) -> Self::Insert {
		ReporterPresaveForInsert {
			organization_id,
			reporter_title: self.reporter_title,
			reporter_title_null_flavor: self.reporter_title_null_flavor,
			reporter_given_name: self.reporter_given_name,
			reporter_given_name_null_flavor: self.reporter_given_name_null_flavor,
			reporter_middle_name: self.reporter_middle_name,
			reporter_middle_name_null_flavor: self.reporter_middle_name_null_flavor,
			reporter_family_name: self.reporter_family_name,
			reporter_family_name_null_flavor: self.reporter_family_name_null_flavor,
			organization: self.organization,
			organization_null_flavor: self.organization_null_flavor,
			department: self.department,
			department_null_flavor: self.department_null_flavor,
			street: self.street,
			street_null_flavor: self.street_null_flavor,
			city: self.city,
			city_null_flavor: self.city_null_flavor,
			state: self.state,
			state_null_flavor: self.state_null_flavor,
			postcode: self.postcode,
			postcode_null_flavor: self.postcode_null_flavor,
			telephone: self.telephone,
			telephone_null_flavor: self.telephone_null_flavor,
			reporter_email: self.reporter_email,
			reporter_email_null_flavor: self.reporter_email_null_flavor,
			country_code: self.country_code,
			qualification: self.qualification,
			qualification_kr1: self.qualification_kr1,
			primary_source_regulatory: self.primary_source_regulatory,
			qualification_null_flavor: self.qualification_null_flavor,
		}
	}
}

#[derive(Default, Fields, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReporterPresaveForUpdate {
	pub deleted: Option<bool>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_title: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_title_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_given_name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_given_name_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_middle_name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_middle_name_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_family_name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_family_name_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub organization: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub organization_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub department: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub department_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub street: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub street_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub city: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub city_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub state: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub state_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub postcode: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub postcode_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub telephone: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub telephone_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_email: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_email_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub country_code: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub qualification: Option<String>,
	// MFDS.C.2.r.4.KR.1 - Other health professional type
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub qualification_kr1: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub primary_source_regulatory: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub qualification_null_flavor: Option<String>,
}

pub struct ReporterPresaveBmc;

impl DbBmc for ReporterPresaveBmc {
	const TABLE: &'static str = "reporter_presaves";
}

impl ReporterPresaveBmc {
	pub async fn create(
		ctx: &Ctx,
		mm: &ModelManager,
		mut data: ReporterPresaveForCreate,
	) -> Result<Uuid> {
		let _ = clear_blank_patch_fields!(
			data,
			[
				reporter_title,
				reporter_title_null_flavor,
				reporter_given_name,
				reporter_given_name_null_flavor,
				reporter_middle_name,
				reporter_middle_name_null_flavor,
				reporter_family_name,
				reporter_family_name_null_flavor,
				organization,
				organization_null_flavor,
				department,
				department_null_flavor,
				street,
				street_null_flavor,
				city,
				city_null_flavor,
				state,
				state_null_flavor,
				postcode,
				postcode_null_flavor,
				telephone,
				telephone_null_flavor,
				reporter_email,
				reporter_email_null_flavor,
				country_code,
				qualification,
				qualification_kr1,
				primary_source_regulatory,
				qualification_null_flavor
			]
		);
		Self::validate_null_flavors(
			data.reporter_title_null_flavor.as_deref(),
			data.reporter_given_name_null_flavor.as_deref(),
			data.reporter_middle_name_null_flavor.as_deref(),
			data.reporter_family_name_null_flavor.as_deref(),
			data.organization_null_flavor.as_deref(),
			data.department_null_flavor.as_deref(),
			data.street_null_flavor.as_deref(),
			data.city_null_flavor.as_deref(),
			data.state_null_flavor.as_deref(),
			data.postcode_null_flavor.as_deref(),
			data.telephone_null_flavor.as_deref(),
			data.reporter_email_null_flavor.as_deref(),
			data.qualification_null_flavor.as_deref(),
		)?;
		Self::validate_identity(
			data.reporter_given_name.as_deref(),
			data.reporter_given_name_null_flavor.as_deref(),
			data.organization.as_deref(),
			data.organization_null_flavor.as_deref(),
			data.qualification.as_deref(),
			data.qualification_null_flavor.as_deref(),
		)?;
		Self::ensure_unique_identity(
			ctx,
			mm,
			None,
			data.reporter_given_name.as_deref(),
			data.organization.as_deref(),
			data.qualification.as_deref(),
		)
		.await?;
		base_uuid::create::<Self, _>(
			ctx,
			mm,
			data.into_insert(ctx.organization_id()),
		)
		.await
	}

	pub async fn get(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
	) -> Result<ReporterPresave> {
		base_uuid::get::<Self, _>(ctx, mm, id).await
	}

	pub async fn list(
		ctx: &Ctx,
		mm: &ModelManager,
		list_options: Option<ListOptions>,
	) -> Result<Vec<ReporterPresave>> {
		base_uuid::list::<Self, _, Vec<PresaveListFilter>>(
			ctx,
			mm,
			None,
			list_options,
		)
		.await
	}

	pub async fn update(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
		mut data: ReporterPresaveForUpdate,
	) -> Result<()> {
		let clear_fields = clear_blank_patch_fields!(
			data,
			[
				reporter_title,
				reporter_title_null_flavor,
				reporter_given_name,
				reporter_given_name_null_flavor,
				reporter_middle_name,
				reporter_middle_name_null_flavor,
				reporter_family_name,
				reporter_family_name_null_flavor,
				organization,
				organization_null_flavor,
				department,
				department_null_flavor,
				street,
				street_null_flavor,
				city,
				city_null_flavor,
				state,
				state_null_flavor,
				postcode,
				postcode_null_flavor,
				telephone,
				telephone_null_flavor,
				reporter_email,
				reporter_email_null_flavor,
				country_code,
				qualification,
				qualification_kr1,
				primary_source_regulatory,
				qualification_null_flavor,
			]
		);
		if data.deleted == Some(true) {
			return Err(validation_error(
				"presave deletion must use lifecycle service",
			));
		}
		let current = Self::get(ctx, mm, id).await?;
		ensure_parent_update_allowed(current.deleted, data.deleted)?;
		Self::validate_null_flavors(
			data.reporter_title_null_flavor.as_deref(),
			data.reporter_given_name_null_flavor.as_deref(),
			data.reporter_middle_name_null_flavor.as_deref(),
			data.reporter_family_name_null_flavor.as_deref(),
			data.organization_null_flavor.as_deref(),
			data.department_null_flavor.as_deref(),
			data.street_null_flavor.as_deref(),
			data.city_null_flavor.as_deref(),
			data.state_null_flavor.as_deref(),
			data.postcode_null_flavor.as_deref(),
			data.telephone_null_flavor.as_deref(),
			data.reporter_email_null_flavor.as_deref(),
			data.qualification_null_flavor.as_deref(),
		)?;
		if data.deleted != Some(true) {
			let reporter_given_name = patched_text(
				&data.reporter_given_name,
				&current.reporter_given_name,
				clear_fields.contains(&"reporter_given_name"),
			);
			let organization = patched_text(
				&data.organization,
				&current.organization,
				clear_fields.contains(&"organization"),
			);
			let qualification = patched_text(
				&data.qualification,
				&current.qualification,
				clear_fields.contains(&"qualification"),
			);
			Self::validate_identity(
				reporter_given_name,
				patched_text(
					&data.reporter_given_name_null_flavor,
					&current.reporter_given_name_null_flavor,
					clear_fields.contains(&"reporter_given_name_null_flavor"),
				),
				organization,
				patched_text(
					&data.organization_null_flavor,
					&current.organization_null_flavor,
					clear_fields.contains(&"organization_null_flavor"),
				),
				qualification,
				patched_text(
					&data.qualification_null_flavor,
					&current.qualification_null_flavor,
					clear_fields.contains(&"qualification_null_flavor"),
				),
			)?;
			Self::ensure_unique_identity(
				ctx,
				mm,
				Some(id),
				reporter_given_name,
				organization,
				qualification,
			)
			.await?;
		}
		base_uuid::update_patch::<Self, _>(ctx, mm, id, data, &clear_fields).await?;
		Ok(())
	}

	pub async fn delete(ctx: &Ctx, mm: &ModelManager, id: Uuid) -> Result<()> {
		PresaveLifecycleService::hard_delete(ctx, mm, PresaveKind::Reporter, id)
			.await
	}

	fn validate_identity(
		reporter_given_name: Option<&str>,
		reporter_given_name_null_flavor: Option<&str>,
		organization: Option<&str>,
		organization_null_flavor: Option<&str>,
		qualification: Option<&str>,
		qualification_null_flavor: Option<&str>,
	) -> Result<()> {
		require_identity(
			(normalized_text(reporter_given_name).is_some()
				|| normalized_text(reporter_given_name_null_flavor).is_some())
				&& (normalized_text(organization).is_some()
					|| normalized_text(organization_null_flavor).is_some())
				&& (normalized_text(qualification).is_some()
					|| normalized_text(qualification_null_flavor).is_some()),
			"reporter presave requires reporter_given_name, organization, and qualification values or nullFlavors",
		)
	}

	fn validate_null_flavors(
		reporter_title_null_flavor: Option<&str>,
		reporter_given_name_null_flavor: Option<&str>,
		reporter_middle_name_null_flavor: Option<&str>,
		reporter_family_name_null_flavor: Option<&str>,
		organization_null_flavor: Option<&str>,
		department_null_flavor: Option<&str>,
		street_null_flavor: Option<&str>,
		city_null_flavor: Option<&str>,
		state_null_flavor: Option<&str>,
		postcode_null_flavor: Option<&str>,
		telephone_null_flavor: Option<&str>,
		reporter_email_null_flavor: Option<&str>,
		qualification_null_flavor: Option<&str>,
	) -> Result<()> {
		const ELEMENT_ALLOWED: &[NullFlavor] =
			&[NullFlavor::MSK, NullFlavor::ASKU, NullFlavor::NASK];
		const TITLE_ALLOWED: &[NullFlavor] = &[
			NullFlavor::MSK,
			NullFlavor::UNK,
			NullFlavor::ASKU,
			NullFlavor::NASK,
		];
		const QUALIFICATION_ALLOWED: &[NullFlavor] = &[NullFlavor::UNK];

		validate_null_flavor_set(
			"reporter_title_null_flavor",
			reporter_title_null_flavor,
			TITLE_ALLOWED,
		)?;
		for (field, value) in [
			(
				"reporter_given_name_null_flavor",
				reporter_given_name_null_flavor,
			),
			(
				"reporter_middle_name_null_flavor",
				reporter_middle_name_null_flavor,
			),
			(
				"reporter_family_name_null_flavor",
				reporter_family_name_null_flavor,
			),
			("organization_null_flavor", organization_null_flavor),
			("department_null_flavor", department_null_flavor),
			("street_null_flavor", street_null_flavor),
			("city_null_flavor", city_null_flavor),
			("state_null_flavor", state_null_flavor),
			("postcode_null_flavor", postcode_null_flavor),
			("telephone_null_flavor", telephone_null_flavor),
			("reporter_email_null_flavor", reporter_email_null_flavor),
		] {
			validate_null_flavor_set(field, value, ELEMENT_ALLOWED)?;
		}
		validate_null_flavor_set(
			"qualification_null_flavor",
			qualification_null_flavor,
			QUALIFICATION_ALLOWED,
		)
	}

	async fn ensure_unique_identity(
		ctx: &Ctx,
		mm: &ModelManager,
		excluding_id: Option<Uuid>,
		reporter_given_name: Option<&str>,
		organization: Option<&str>,
		qualification: Option<&str>,
	) -> Result<()> {
		let reporter_given_name = normalized_text(reporter_given_name);
		let organization = normalized_text(organization);
		let qualification = normalized_text(qualification);
		let duplicate = Self::list(ctx, mm, None).await?.into_iter().any(|row| {
			!row.deleted
				&& Some(row.id) != excluding_id
				&& normalized_text(row.reporter_given_name.as_deref())
					== reporter_given_name
				&& normalized_text(row.organization.as_deref()) == organization
				&& normalized_text(row.qualification.as_deref()) == qualification
		});
		if duplicate {
			Err(duplicate_identity("reporter presave duplicate identity"))
		} else {
			Ok(())
		}
	}
}

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyPresave {
	pub id: Uuid,
	pub organization_id: Uuid,
	pub deleted: bool,
	pub product_presave_id: Option<Uuid>,
	pub study_name: Option<String>,
	pub study_name_null_flavor: Option<String>,
	pub study_name_notation: Option<String>,
	pub sponsor_study_number: Option<String>,
	pub sponsor_study_number_null_flavor: Option<String>,
	pub sponsor_study_number_kind: Option<String>,
	pub study_type_reaction: Option<String>,
	pub study_type_reaction_kr1: Option<String>,
	pub fda_ind_number_occurred: Option<String>,
	pub fda_pre_anda_number_occurred: Option<String>,
	pub edc_sync: Option<bool>,
	pub exclude_case_key_from_sync: Option<bool>,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StudyPresaveForCreate {
	pub product_presave_id: Option<Uuid>,
	pub study_name: Option<String>,
	pub study_name_null_flavor: Option<String>,
	pub study_name_notation: Option<String>,
	pub sponsor_study_number: Option<String>,
	pub sponsor_study_number_null_flavor: Option<String>,
	pub sponsor_study_number_kind: Option<String>,
	pub study_type_reaction: Option<String>,
	pub study_type_reaction_kr1: Option<String>,
	pub fda_ind_number_occurred: Option<String>,
	pub fda_pre_anda_number_occurred: Option<String>,
	pub edc_sync: Option<bool>,
	pub exclude_case_key_from_sync: Option<bool>,
}

#[derive(Fields)]
struct StudyPresaveForInsert {
	organization_id: Uuid,
	product_presave_id: Option<Uuid>,
	study_name: Option<String>,
	study_name_null_flavor: Option<String>,
	study_name_notation: Option<String>,
	sponsor_study_number: Option<String>,
	sponsor_study_number_null_flavor: Option<String>,
	sponsor_study_number_kind: Option<String>,
	study_type_reaction: Option<String>,
	study_type_reaction_kr1: Option<String>,
	fda_ind_number_occurred: Option<String>,
	fda_pre_anda_number_occurred: Option<String>,
	edc_sync: Option<bool>,
	exclude_case_key_from_sync: Option<bool>,
}

impl IntoOrgScopedCreate for StudyPresaveForCreate {
	type Insert = StudyPresaveForInsert;

	fn into_insert(self, organization_id: Uuid) -> Self::Insert {
		StudyPresaveForInsert {
			organization_id,
			product_presave_id: self.product_presave_id,
			study_name: self.study_name,
			study_name_null_flavor: self.study_name_null_flavor,
			study_name_notation: self.study_name_notation,
			sponsor_study_number: self.sponsor_study_number,
			sponsor_study_number_null_flavor: self.sponsor_study_number_null_flavor,
			sponsor_study_number_kind: self.sponsor_study_number_kind,
			study_type_reaction: self.study_type_reaction,
			study_type_reaction_kr1: self.study_type_reaction_kr1,
			fda_ind_number_occurred: self.fda_ind_number_occurred,
			fda_pre_anda_number_occurred: self.fda_pre_anda_number_occurred,
			edc_sync: self.edc_sync,
			exclude_case_key_from_sync: self.exclude_case_key_from_sync,
		}
	}
}

impl StudyPresaveForCreate {
	fn validate_fields(&self) -> Result<()> {
		validate_sponsor_study_number_kind(
			self.sponsor_study_number_kind.as_deref(),
		)?;
		validate_optional_text_max_len(
			"study presave",
			"sponsor_study_number",
			self.sponsor_study_number.as_deref(),
			STUDY_PRESAVE_SPONSOR_STUDY_NUMBER_MAX_LEN,
		)
	}
}

#[derive(Default, Fields, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StudyPresaveForUpdate {
	pub deleted: Option<bool>,
	pub product_presave_id: Option<Uuid>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub study_name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub study_name_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub study_name_notation: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub sponsor_study_number: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub sponsor_study_number_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub sponsor_study_number_kind: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub study_type_reaction: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub study_type_reaction_kr1: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub fda_ind_number_occurred: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub fda_pre_anda_number_occurred: Option<String>,
	pub edc_sync: Option<bool>,
	pub exclude_case_key_from_sync: Option<bool>,
}

impl StudyPresaveForUpdate {
	fn validate_fields(&self) -> Result<()> {
		validate_sponsor_study_number_kind(
			self.sponsor_study_number_kind.as_deref(),
		)?;
		validate_optional_text_max_len(
			"study presave",
			"sponsor_study_number",
			self.sponsor_study_number.as_deref(),
			STUDY_PRESAVE_SPONSOR_STUDY_NUMBER_MAX_LEN,
		)
	}
}

fn validate_sponsor_study_number_kind(value: Option<&str>) -> Result<()> {
	validate_allowed_optional_text(
		"study presave",
		"sponsor_study_number_kind",
		value,
		&["STUDY_NO", "PROTOCOL_NO"],
	)
}

pub struct StudyPresaveBmc;

impl DbBmc for StudyPresaveBmc {
	const TABLE: &'static str = "study_presaves";
}

impl StudyPresaveBmc {
	pub async fn create(
		ctx: &Ctx,
		mm: &ModelManager,
		mut data: StudyPresaveForCreate,
	) -> Result<Uuid> {
		let _ = clear_blank_patch_fields!(
			data,
			[
				study_name,
				study_name_null_flavor,
				study_name_notation,
				sponsor_study_number,
				sponsor_study_number_null_flavor,
				sponsor_study_number_kind,
				study_type_reaction,
				study_type_reaction_kr1,
				fda_ind_number_occurred,
				fda_pre_anda_number_occurred
			]
		);
		data.validate_fields()?;
		Self::validate_identity(
			data.product_presave_id,
			data.sponsor_study_number.as_deref(),
			data.sponsor_study_number_null_flavor.as_deref(),
			data.study_name.as_deref(),
			data.study_name_null_flavor.as_deref(),
			data.study_type_reaction.as_deref(),
		)?;
		Self::ensure_unique_identity(
			ctx,
			mm,
			None,
			data.product_presave_id,
			data.sponsor_study_number.as_deref(),
		)
		.await?;
		base_uuid::create::<Self, _>(
			ctx,
			mm,
			data.into_insert(ctx.organization_id()),
		)
		.await
	}

	pub async fn get(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
	) -> Result<StudyPresave> {
		base_uuid::get::<Self, _>(ctx, mm, id).await
	}

	pub async fn list(
		ctx: &Ctx,
		mm: &ModelManager,
		list_options: Option<ListOptions>,
	) -> Result<Vec<StudyPresave>> {
		base_uuid::list::<Self, _, Vec<PresaveListFilter>>(
			ctx,
			mm,
			None,
			list_options,
		)
		.await
	}

	pub async fn update(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
		mut data: StudyPresaveForUpdate,
	) -> Result<()> {
		let clear_fields = clear_blank_patch_fields!(
			data,
			[
				study_name,
				study_name_null_flavor,
				study_name_notation,
				sponsor_study_number,
				sponsor_study_number_null_flavor,
				sponsor_study_number_kind,
				study_type_reaction,
				study_type_reaction_kr1,
				fda_ind_number_occurred,
				fda_pre_anda_number_occurred
			]
		);
		data.validate_fields()?;
		if data.deleted == Some(true) {
			return Err(validation_error(
				"presave deletion must use lifecycle service",
			));
		}
		let current = Self::get(ctx, mm, id).await?;
		ensure_parent_update_allowed(current.deleted, data.deleted)?;
		if data.deleted != Some(true) {
			let product_presave_id =
				data.product_presave_id.or(current.product_presave_id);
			let sponsor_study_number = patched_text(
				&data.sponsor_study_number,
				&current.sponsor_study_number,
				clear_fields.contains(&"sponsor_study_number"),
			);
			let study_name = patched_text(
				&data.study_name,
				&current.study_name,
				clear_fields.contains(&"study_name"),
			);
			let study_name_null_flavor = data.study_name_null_flavor.as_deref();
			let study_name_null_flavor = if clear_fields
				.contains(&"study_name_null_flavor")
			{
				None
			} else {
				study_name_null_flavor.or(current.study_name_null_flavor.as_deref())
			};
			let sponsor_study_number_null_flavor =
				data.sponsor_study_number_null_flavor.as_deref();
			let sponsor_study_number_null_flavor =
				if clear_fields.contains(&"sponsor_study_number_null_flavor") {
					None
				} else {
					sponsor_study_number_null_flavor
						.or(current.sponsor_study_number_null_flavor.as_deref())
				};
			let study_type_reaction = patched_text(
				&data.study_type_reaction,
				&current.study_type_reaction,
				clear_fields.contains(&"study_type_reaction"),
			);
			Self::validate_identity(
				product_presave_id,
				sponsor_study_number,
				sponsor_study_number_null_flavor,
				study_name,
				study_name_null_flavor,
				study_type_reaction,
			)?;
			Self::ensure_unique_identity(
				ctx,
				mm,
				Some(id),
				product_presave_id,
				sponsor_study_number,
			)
			.await?;
		}
		base_uuid::update_patch::<Self, _>(ctx, mm, id, data, &clear_fields).await
	}

	pub async fn delete(ctx: &Ctx, mm: &ModelManager, id: Uuid) -> Result<()> {
		PresaveLifecycleService::hard_delete(ctx, mm, PresaveKind::Study, id).await
	}

	fn validate_identity(
		product_presave_id: Option<Uuid>,
		sponsor_study_number: Option<&str>,
		sponsor_study_number_null_flavor: Option<&str>,
		study_name: Option<&str>,
		study_name_null_flavor: Option<&str>,
		study_type_reaction: Option<&str>,
	) -> Result<()> {
		require_identity(
			product_presave_id.is_some()
				&& (normalized_text(sponsor_study_number).is_some()
					|| normalized_text(sponsor_study_number_null_flavor).is_some())
				&& (normalized_text(study_name).is_some()
					|| normalized_text(study_name_null_flavor).is_some())
				&& normalized_text(study_type_reaction).is_some(),
			"study presave requires product_presave_id, sponsor_study_number, study_name, and study_type_reaction",
		)
	}

	async fn ensure_unique_identity(
		ctx: &Ctx,
		mm: &ModelManager,
		excluding_id: Option<Uuid>,
		product_presave_id: Option<Uuid>,
		sponsor_study_number: Option<&str>,
	) -> Result<()> {
		let sponsor_study_number = normalized_text(sponsor_study_number);
		let duplicate = Self::list(ctx, mm, None).await?.into_iter().any(|row| {
			!row.deleted
				&& Some(row.id) != excluding_id
				&& row.product_presave_id == product_presave_id
				&& normalized_text(row.sponsor_study_number.as_deref())
					== sponsor_study_number
		});
		if duplicate {
			Err(duplicate_identity("study presave duplicate identity"))
		} else {
			Ok(())
		}
	}
}

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
pub struct StudyPresaveRegistrationNumber {
	pub id: Uuid,
	pub study_presave_id: Uuid,
	pub sequence_number: i32,
	pub registration_number: Option<String>,
	pub registration_number_null_flavor: Option<String>,
	pub country_code: Option<String>,
	pub country_code_null_flavor: Option<String>,
	pub deleted: bool,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Fields, Deserialize)]
pub struct StudyPresaveRegistrationNumberForCreate {
	pub study_presave_id: Uuid,
	pub sequence_number: i32,
	pub registration_number: Option<String>,
	pub registration_number_null_flavor: Option<String>,
	pub country_code: Option<String>,
	pub country_code_null_flavor: Option<String>,
	pub deleted: Option<bool>,
}

#[derive(Default, Fields, Deserialize)]
pub struct StudyPresaveRegistrationNumberForUpdate {
	pub sequence_number: Option<i32>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub registration_number: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub registration_number_null_flavor: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub country_code: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub country_code_null_flavor: Option<String>,
	pub deleted: Option<bool>,
}

impl StudyPresaveRegistrationNumberForCreate {
	fn validate_fields(&self) -> Result<()> {
		validate_optional_text_max_len(
			"study presave registration number",
			"registration_number",
			self.registration_number.as_deref(),
			STUDY_PRESAVE_REGISTRATION_NUMBER_MAX_LEN,
		)
	}
}

impl StudyPresaveRegistrationNumberForUpdate {
	fn validate_fields(&self) -> Result<()> {
		validate_optional_text_max_len(
			"study presave registration number",
			"registration_number",
			self.registration_number.as_deref(),
			STUDY_PRESAVE_REGISTRATION_NUMBER_MAX_LEN,
		)
	}
}

pub struct StudyPresaveRegistrationNumberBmc;

impl DbBmc for StudyPresaveRegistrationNumberBmc {
	const TABLE: &'static str = "study_presave_registration_numbers";
}

impl StudyPresaveRegistrationNumberBmc {
	pub async fn create(
		ctx: &Ctx,
		mm: &ModelManager,
		mut data: StudyPresaveRegistrationNumberForCreate,
	) -> Result<Uuid> {
		data.validate_fields()?;
		let _ = clear_blank_patch_fields!(
			data,
			[
				registration_number,
				registration_number_null_flavor,
				country_code,
				country_code_null_flavor
			]
		);
		base_uuid::create::<Self, _>(ctx, mm, data).await
	}

	pub async fn get(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
	) -> Result<StudyPresaveRegistrationNumber> {
		base_uuid::get::<Self, _>(ctx, mm, id).await
	}

	pub async fn list(
		ctx: &Ctx,
		mm: &ModelManager,
		list_options: Option<ListOptions>,
	) -> Result<Vec<StudyPresaveRegistrationNumber>> {
		base_uuid::list::<Self, _, Vec<PresaveListFilter>>(
			ctx,
			mm,
			None,
			list_options,
		)
		.await
	}

	pub async fn update(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
		mut data: StudyPresaveRegistrationNumberForUpdate,
	) -> Result<()> {
		let clear_fields = clear_blank_patch_fields!(
			data,
			[
				registration_number,
				registration_number_null_flavor,
				country_code,
				country_code_null_flavor,
			]
		);
		data.validate_fields()?;
		base_uuid::update_patch::<Self, _>(ctx, mm, id, data, &clear_fields).await
	}

	pub async fn delete(ctx: &Ctx, mm: &ModelManager, id: Uuid) -> Result<()> {
		base_uuid::delete::<Self>(ctx, mm, id).await
	}

	pub async fn list_by_parent(
		ctx: &Ctx,
		mm: &ModelManager,
		parent_id: Uuid,
	) -> Result<Vec<StudyPresaveRegistrationNumber>> {
		let dbx = mm.dbx();
		dbx.begin_txn().await?;
		if let Err(err) =
			crate::model::store::set_full_context_from_ctx_dbx(dbx, ctx).await
		{
			dbx.rollback_txn().await?;
			return Err(err);
		}

		let sql = "SELECT * FROM study_presave_registration_numbers WHERE study_presave_id = $1 ORDER BY sequence_number ASC, id ASC";
		let rows = match dbx
			.fetch_all(
				sqlx::query_as::<_, StudyPresaveRegistrationNumber>(sql)
					.bind(parent_id),
			)
			.await
		{
			Ok(rows) => rows,
			Err(err) => {
				dbx.rollback_txn().await?;
				return Err(err.into());
			}
		};
		dbx.commit_txn().await?;
		Ok(rows)
	}
}

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
pub struct StudyPresaveFdaCrossReportedIndNumber {
	pub id: Uuid,
	pub study_presave_id: Uuid,
	pub sequence_number: i32,
	pub ind_number: Option<String>,
	pub ind_number_null_flavor: Option<String>,
	pub deleted: bool,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Fields, Deserialize)]
pub struct StudyPresaveFdaCrossReportedIndNumberForCreate {
	pub study_presave_id: Uuid,
	pub sequence_number: i32,
	pub ind_number: Option<String>,
	pub ind_number_null_flavor: Option<String>,
	pub deleted: Option<bool>,
}

#[derive(Default, Fields, Deserialize)]
pub struct StudyPresaveFdaCrossReportedIndNumberForUpdate {
	pub sequence_number: Option<i32>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub ind_number: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub ind_number_null_flavor: Option<String>,
	pub deleted: Option<bool>,
}

pub struct StudyPresaveFdaCrossReportedIndNumberBmc;

impl DbBmc for StudyPresaveFdaCrossReportedIndNumberBmc {
	const TABLE: &'static str = "study_presave_fda_cross_reported_ind_numbers";
}

impl StudyPresaveFdaCrossReportedIndNumberBmc {
	pub async fn create(
		ctx: &Ctx,
		mm: &ModelManager,
		mut data: StudyPresaveFdaCrossReportedIndNumberForCreate,
	) -> Result<Uuid> {
		let _ =
			clear_blank_patch_fields!(data, [ind_number, ind_number_null_flavor]);
		base_uuid::create::<Self, _>(ctx, mm, data).await
	}

	pub async fn get(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
	) -> Result<StudyPresaveFdaCrossReportedIndNumber> {
		base_uuid::get::<Self, _>(ctx, mm, id).await
	}

	pub async fn update(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
		mut data: StudyPresaveFdaCrossReportedIndNumberForUpdate,
	) -> Result<()> {
		let clear_fields =
			clear_blank_patch_fields!(data, [ind_number, ind_number_null_flavor]);
		base_uuid::update_patch::<Self, _>(ctx, mm, id, data, &clear_fields).await
	}

	pub async fn delete(ctx: &Ctx, mm: &ModelManager, id: Uuid) -> Result<()> {
		base_uuid::delete::<Self>(ctx, mm, id).await
	}

	pub async fn list_by_parent(
		ctx: &Ctx,
		mm: &ModelManager,
		parent_id: Uuid,
	) -> Result<Vec<StudyPresaveFdaCrossReportedIndNumber>> {
		let dbx = mm.dbx();
		dbx.begin_txn().await?;
		if let Err(err) = set_full_context_from_ctx_dbx(dbx, ctx).await {
			dbx.rollback_txn().await?;
			return Err(err);
		}
		let rows = match dbx
			.fetch_all(
				sqlx::query_as::<_, StudyPresaveFdaCrossReportedIndNumber>(
					"SELECT * FROM study_presave_fda_cross_reported_ind_numbers WHERE study_presave_id = $1 ORDER BY sequence_number ASC, id ASC",
				)
				.bind(parent_id),
			)
			.await
		{
			Ok(rows) => rows,
			Err(err) => {
				dbx.rollback_txn().await?;
				return Err(err.into());
			}
		};
		dbx.commit_txn().await?;
		Ok(rows)
	}
}

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
pub struct StudyPresaveProduct {
	pub id: Uuid,
	pub study_presave_id: Uuid,
	pub sequence_number: i32,
	pub product_presave_id: Option<Uuid>,
	pub product_name: Option<String>,
	pub deleted: bool,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Fields, Deserialize)]
pub struct StudyPresaveProductForCreate {
	pub study_presave_id: Uuid,
	pub sequence_number: i32,
	pub product_presave_id: Option<Uuid>,
	pub product_name: Option<String>,
	pub deleted: Option<bool>,
}

#[derive(Default, Fields, Deserialize)]
pub struct StudyPresaveProductForUpdate {
	pub sequence_number: Option<i32>,
	pub product_presave_id: Option<Uuid>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub product_name: Option<String>,
	pub deleted: Option<bool>,
}

impl_child_bmc!(
	StudyPresaveProductBmc,
	StudyPresaveProduct,
	StudyPresaveProductForCreate,
	StudyPresaveProductForUpdate,
	"study_presave_products",
	"study_presave_id",
	[product_name]
);

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
pub struct StudyPresaveReporter {
	pub id: Uuid,
	pub study_presave_id: Uuid,
	pub sequence_number: i32,
	pub reporter_presave_id: Option<Uuid>,
	pub reporter_organization: Option<String>,
	pub reporter_given_name: Option<String>,
	pub reporter_qualification: Option<String>,
	pub deleted: bool,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Fields, Deserialize)]
pub struct StudyPresaveReporterForCreate {
	pub study_presave_id: Uuid,
	pub sequence_number: i32,
	pub reporter_presave_id: Option<Uuid>,
	pub reporter_organization: Option<String>,
	pub reporter_given_name: Option<String>,
	pub reporter_qualification: Option<String>,
	pub deleted: Option<bool>,
}

#[derive(Default, Fields, Deserialize)]
pub struct StudyPresaveReporterForUpdate {
	pub sequence_number: Option<i32>,
	pub reporter_presave_id: Option<Uuid>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_organization: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_given_name: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub reporter_qualification: Option<String>,
	pub deleted: Option<bool>,
}

impl_child_bmc!(
	StudyPresaveReporterBmc,
	StudyPresaveReporter,
	StudyPresaveReporterForCreate,
	StudyPresaveReporterForUpdate,
	"study_presave_reporters",
	"study_presave_id",
	[
		reporter_organization,
		reporter_given_name,
		reporter_qualification
	]
);

#[derive(Debug, Clone, Fields, FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NarrativePresave {
	pub id: Uuid,
	pub organization_id: Uuid,
	pub deleted: bool,
	pub template_title: Option<String>,
	pub case_narrative: Option<String>,
	pub case_narrative_notation: Option<String>,
	pub additional_information: Option<String>,
	pub created_at: OffsetDateTime,
	pub updated_at: OffsetDateTime,
	pub created_by: Uuid,
	pub updated_by: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NarrativePresaveForCreate {
	pub template_title: Option<String>,
	pub case_narrative: Option<String>,
	pub case_narrative_notation: Option<String>,
	pub additional_information: Option<String>,
}

#[derive(Fields)]
struct NarrativePresaveForInsert {
	organization_id: Uuid,
	template_title: Option<String>,
	case_narrative: Option<String>,
	case_narrative_notation: Option<String>,
	additional_information: Option<String>,
}

impl IntoOrgScopedCreate for NarrativePresaveForCreate {
	type Insert = NarrativePresaveForInsert;

	fn into_insert(self, organization_id: Uuid) -> Self::Insert {
		NarrativePresaveForInsert {
			organization_id,
			template_title: self.template_title,
			case_narrative: self.case_narrative,
			case_narrative_notation: self.case_narrative_notation,
			additional_information: self.additional_information,
		}
	}
}

#[derive(Default, Fields, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NarrativePresaveForUpdate {
	pub deleted: Option<bool>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub template_title: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub case_narrative: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub case_narrative_notation: Option<String>,
	#[serde(default, deserialize_with = "deserialize_clearable_text")]
	pub additional_information: Option<String>,
}

pub struct NarrativePresaveBmc;

impl DbBmc for NarrativePresaveBmc {
	const TABLE: &'static str = "narrative_presaves";
}

impl NarrativePresaveBmc {
	pub async fn create(
		ctx: &Ctx,
		mm: &ModelManager,
		mut data: NarrativePresaveForCreate,
	) -> Result<Uuid> {
		let _ = clear_blank_patch_fields!(
			data,
			[
				template_title,
				case_narrative,
				case_narrative_notation,
				additional_information
			]
		);
		let identity = narrative_presave_identity(
			data.case_narrative.as_deref(),
			data.additional_information.as_deref(),
		);
		Self::validate_identity(identity.as_deref())?;
		Self::ensure_unique_identity(ctx, mm, None, identity.as_deref()).await?;
		base_uuid::create::<Self, _>(
			ctx,
			mm,
			data.into_insert(ctx.organization_id()),
		)
		.await
	}

	pub async fn get(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
	) -> Result<NarrativePresave> {
		base_uuid::get::<Self, _>(ctx, mm, id).await
	}

	pub async fn list(
		ctx: &Ctx,
		mm: &ModelManager,
		list_options: Option<ListOptions>,
	) -> Result<Vec<NarrativePresave>> {
		base_uuid::list::<Self, _, Vec<PresaveListFilter>>(
			ctx,
			mm,
			None,
			list_options,
		)
		.await
	}

	pub async fn update(
		ctx: &Ctx,
		mm: &ModelManager,
		id: Uuid,
		mut data: NarrativePresaveForUpdate,
	) -> Result<()> {
		let clear_fields = clear_blank_patch_fields!(
			data,
			[
				template_title,
				case_narrative,
				case_narrative_notation,
				additional_information
			]
		);
		if data.deleted == Some(true) {
			return Err(validation_error(
				"presave deletion must use lifecycle service",
			));
		}
		let current = Self::get(ctx, mm, id).await?;
		ensure_parent_update_allowed(current.deleted, data.deleted)?;
		if data.deleted != Some(true) {
			let case_narrative = patched_text(
				&data.case_narrative,
				&current.case_narrative,
				clear_fields.contains(&"case_narrative"),
			);
			let additional_information = patched_text(
				&data.additional_information,
				&current.additional_information,
				clear_fields.contains(&"additional_information"),
			);
			let identity =
				narrative_presave_identity(case_narrative, additional_information);
			Self::validate_identity(identity.as_deref())?;
			Self::ensure_unique_identity(ctx, mm, Some(id), identity.as_deref())
				.await?;
		}
		base_uuid::update_patch::<Self, _>(ctx, mm, id, data, &clear_fields).await
	}

	pub async fn delete(ctx: &Ctx, mm: &ModelManager, id: Uuid) -> Result<()> {
		base_uuid::delete::<Self>(ctx, mm, id).await
	}

	fn validate_identity(name: Option<&str>) -> Result<()> {
		require_identity(
			normalized_text(name).is_some(),
			"narrative presave requires name",
		)
	}

	async fn ensure_unique_identity(
		ctx: &Ctx,
		mm: &ModelManager,
		excluding_id: Option<Uuid>,
		name: Option<&str>,
	) -> Result<()> {
		let name = normalized_text(name);
		let duplicate = Self::list(ctx, mm, None).await?.into_iter().any(|row| {
			let row_identity = narrative_presave_identity(
				row.case_narrative.as_deref(),
				row.additional_information.as_deref(),
			);
			!row.deleted
				&& Some(row.id) != excluding_id
				&& normalized_text(row_identity.as_deref()) == name
		});
		if duplicate {
			Err(duplicate_identity("narrative presave duplicate identity"))
		} else {
			Ok(())
		}
	}
}
