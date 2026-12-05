use axum::{body::Body, extract::{FromRequest, Request}, http::{header::CONTENT_TYPE, Method}, middleware::Next, response::Response};
use lib_rest_core::{ConstraintViolation, Error, Result};
use serde_json::Value;

// These APIs replace a list, but omitted fields within a retained row are not deletions.
pub fn preserve_omitted_row_fields(rows: &mut Value, stored: &Value, identity: &str) -> Result<()> {
    let rows = rows.as_array_mut().ok_or_else(|| Error::BadRequest { message: "updated rows must be an array".into() })?;
    let stored = stored.as_array().ok_or_else(|| Error::BadRequest { message: "stored rows must be an array".into() })?;
    for row in rows {
        let fields = row.as_object_mut().ok_or_else(|| Error::BadRequest { message: "updated row must be an object".into() })?;
        let id = fields.get(identity).and_then(Value::as_str).ok_or_else(|| Error::BadRequest { message: format!("{identity} is required for every row") })?;
        if let Some(previous) = stored.iter().find(|previous| previous.get(identity).and_then(Value::as_str) == Some(id)) {
            let previous = previous.as_object().ok_or_else(|| Error::BadRequest { message: "stored row must be an object".into() })?;
            for (name, value) in previous {
                if !fields.contains_key(name) { fields.insert(name.clone(), value.clone()); }
            }
        }
    }
    Ok(())
}

fn reject_blank_strings(value: &Value, path: &str) -> Result<()> {
    match value {
        Value::String(text) if text.trim().is_empty() => return Err(Error::ConstraintViolation(ConstraintViolation {
            rule_code: "INPUT.EMPTY.REJECTED".into(),
            path: path.into(),
            message: "empty strings are not allowed; omit unchanged fields or use null to clear a value".into(),
        })),
        Value::Object(fields) => for (key, value) in fields {
            reject_blank_strings(value, &format!("{path}.{key}"))?;
        },
        Value::Array(values) => for (index, value) in values.iter().enumerate() {
            reject_blank_strings(value, &format!("{path}.{index}"))?;
        },
        _ => {},
    }
    Ok(())
}

pub async fn validate_json_write(request: Request, next: Next) -> Result<Response> {
    let writes = matches!(*request.method(), Method::POST | Method::PUT | Method::PATCH | Method::DELETE);
    let is_json = request.headers().get(CONTENT_TYPE).and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            let mime = value.split(';').next().map(str::trim);
            mime.is_some_and(|mime| mime.eq_ignore_ascii_case("application/json") || mime.to_ascii_lowercase().ends_with("+json"))
        });
    if !writes || !is_json {
        return Ok(next.run(request).await);
    }
    // Preserve the original bytes and the extractor's configured body limit.
    let (parts, body) = request.into_parts();
    let bytes = axum::body::Bytes::from_request(Request::from_parts(parts.clone(), body), &()).await
        .map_err(|_| Error::BadRequest { message: "request body could not be read within its configured size limit".into() })?;
    if !bytes.is_empty() {
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| Error::BadRequest { message: "request body must contain valid JSON".into() })?;
        reject_blank_strings(&value, "$")?;
    }
    Ok(next.run(Request::from_parts(parts, Body::from(bytes))).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn replacement_lists_preserve_omissions_but_not_explicit_clears_or_removed_rows() {
        let stored = json!([{"id":"a", "body":"keep", "date":"2026-12-04"}, {"id":"removed"}]);
        let mut rows = json!([{"id":"a", "date":null}, {"id":"new", "body":"new"}]);
        preserve_omitted_row_fields(&mut rows, &stored, "id").expect("valid row updates");
        assert_eq!(rows, json!([{"id":"a", "date":null, "body":"keep"}, {"id":"new", "body":"new"}]));
        assert!(preserve_omitted_row_fields(&mut json!([{}]), &stored, "id").is_err());
    }

    #[test]
    fn rejects_blanks_at_any_depth_without_changing_values() {
        for blank in ["", " ", "\t\n"] {
            let error = reject_blank_strings(&json!({"rows": [{"value": blank}]}), "$").expect_err("blank must fail");
            match error {
                Error::ConstraintViolation(issue) => assert_eq!(issue.path, "$.rows.0.value"),
                other => panic!("unexpected error: {other:?}"),
            }
        }
        let value = json!({"clear": null, "false": false, "zero": 0, "array": [], "text": "  preserved\n text  "});
        reject_blank_strings(&value, "$").expect("nonblank and explicit clears must pass");
        assert_eq!(value["text"], "  preserved\n text  ");
    }
}
