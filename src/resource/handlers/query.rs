//! Query Protocol Handler
//!
//! Handles AWS Query protocol (used by EC2, IAM, RDS, etc.)
//! - Request: GET with Action=X&Version=Y as query params
//! - Response: XML

use super::ProtocolHandler;
use crate::aws::client::AwsClients;
use crate::aws::http::xml_to_json;
use crate::resource::path_extractor::extract_list;
use crate::resource::protocol::ApiConfig;
use anyhow::Result;
use serde_json::Value;

pub struct QueryProtocolHandler;

/// Filter values arrive as a string (one value) or an array (several values).
fn filter_values(value: &Value) -> Vec<&str> {
    match value {
        Value::String(s) => vec![s.as_str()],
        Value::Array(arr) => arr.iter().filter_map(|v| v.as_str()).collect(),
        _ => Vec::new(),
    }
}

impl QueryProtocolHandler {
    /// Execute the API request (async implementation)
    pub async fn execute_impl(
        &self,
        clients: &AwsClients,
        service: &str,
        config: &ApiConfig,
        params: &Value,
    ) -> Result<String> {
        let action = config
            .action
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Query protocol requires 'action' field"))?;

        // Build query parameters from params Value
        let mut query_params: Vec<(String, String)> = Vec::new();

        // Check if there's a dynamic owner filter that should override static Owner params
        let has_owner_filter = params
            .as_object()
            .map(|m| m.keys().any(|k| k.starts_with("owner:")))
            .unwrap_or(false);

        // Add static params from config (skip Owner.* if dynamic owner filter is present)
        for (key, value) in &config.static_params {
            if has_owner_filter && key.starts_with("Owner.") {
                continue; // Skip static Owner params when dynamic owner filter is used
            }
            if let Some(s) = value.as_str() {
                query_params.push((key.clone(), s.to_string()));
            }
        }

        // Add pagination params if configured
        if let Some(pagination) = &config.pagination {
            // Add max results
            if let Some(max_param) = &pagination.max_results_param {
                let max_value = pagination.max_results.unwrap_or(100);
                query_params.push((max_param.clone(), max_value.to_string()));
            }
            // Add page token if provided
            if let Some(token) = params.get("_page_token").and_then(|v| v.as_str()) {
                if let Some(input_token) = &pagination.input_token {
                    query_params.push((input_token.clone(), token.to_string()));
                }
            }
        }

        // Track filter index for AWS Filters
        let mut filter_index = 1;
        // Track owner index for Owner params (AMIs)
        let mut owner_index = 1;

        // Add dynamic params
        if let Value::Object(map) = params {
            for (key, value) in map {
                // Skip internal params
                if key.starts_with('_') {
                    continue;
                }

                // Handle tag filters (format: "tag:KeyName" -> Filter.N.Name=tag:KeyName, Filter.N.Value.1=value)
                if key.starts_with("tag:") {
                    let values = filter_values(value);
                    if !values.is_empty() {
                        // Add Filter.N.Name=tag:KeyName
                        query_params.push((format!("Filter.{}.Name", filter_index), key.clone()));
                        // Add Filter.N.Value.M for each value
                        for (i, s) in values.iter().enumerate() {
                            query_params.push((
                                format!("Filter.{}.Value.{}", filter_index, i + 1),
                                s.to_string(),
                            ));
                        }
                        filter_index += 1;
                    }
                    continue;
                }

                // Handle owner filter for AMIs (format: "owner:VALUE" -> Owner.N=VALUE)
                // Supports: self, amazon, aws-marketplace, or AWS account ID
                if key.starts_with("owner:") {
                    for s in filter_values(value) {
                        query_params.push((format!("Owner.{}", owner_index), s.to_string()));
                        owner_index += 1;
                    }
                    continue;
                }

                // Handle generic filters (format: "filter:key" -> Filter.N.Name=key, Filter.N.Value.1=value)
                if let Some(filter_key) = key.strip_prefix("filter:") {
                    let values = filter_values(value);
                    if !values.is_empty() {
                        query_params.push((
                            format!("Filter.{}.Name", filter_index),
                            filter_key.to_string(),
                        ));
                        for (i, s) in values.iter().enumerate() {
                            query_params.push((
                                format!("Filter.{}.Value.{}", filter_index, i + 1),
                                s.to_string(),
                            ));
                        }
                        filter_index += 1;
                    }
                    continue;
                }

                // Apply param_mapping if defined (e.g., "user_name" -> "UserName")
                let mapped_key = config
                    .param_mapping
                    .get(key)
                    .cloned()
                    .unwrap_or_else(|| key.clone());

                match value {
                    Value::String(s) => {
                        query_params.push((mapped_key, s.clone()));
                    }
                    Value::Array(arr) => {
                        // Handle array params (e.g., InstanceId.1, InstanceId.2)
                        for (i, item) in arr.iter().enumerate() {
                            if let Some(s) = item.as_str() {
                                query_params
                                    .push((format!("{}.{}", mapped_key, i + 1), s.to_string()));
                            }
                        }
                    }
                    Value::Number(n) => {
                        query_params.push((mapped_key, n.to_string()));
                    }
                    Value::Bool(b) => {
                        query_params.push((mapped_key, b.to_string()));
                    }
                    _ => {}
                }
            }
        }

        // Convert to slice of tuples for the HTTP client
        let params_refs: Vec<(&str, &str)> = query_params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        clients
            .http
            .query_request(service, action, &params_refs)
            .await
    }
}

impl ProtocolHandler for QueryProtocolHandler {
    fn parse_items(
        &self,
        response: &str,
        config: &ApiConfig,
    ) -> Result<(Vec<Value>, Option<String>)> {
        // Convert XML to JSON
        let json = xml_to_json(response)?;

        // Extract items using response_root path
        let items = if let Some(root) = &config.response_root {
            extract_list(&json, root)
        } else {
            vec![]
        };

        // Extract next token if pagination is configured
        let next_token = config
            .pagination
            .as_ref()
            .and_then(|p| p.output_token.as_ref())
            .and_then(|path| {
                let token = crate::resource::path_extractor::extract_by_path(&json, path);
                token.as_str().map(|s| s.to_string())
            });

        Ok((items, next_token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_ec2_response() {
        // Simulated EC2 DescribeInstances XML-to-JSON response
        let response = r#"
        {
            "DescribeInstancesResponse": {
                "reservationSet": {
                    "item": {
                        "instancesSet": {
                            "item": {
                                "instanceId": "i-12345",
                                "instanceState": {
                                    "name": "running"
                                }
                            }
                        }
                    }
                }
            }
        }
        "#;

        // We need to test with actual XML, but for unit test we can test JSON parsing
        let json: Value = serde_json::from_str(response).unwrap();
        let items = extract_list(
            &json,
            "/DescribeInstancesResponse/reservationSet/item/instancesSet/item",
        );

        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["instanceId"], "i-12345");
    }

    #[test]
    fn test_filter_values_single_string_and_array() {
        assert_eq!(filter_values(&Value::String("msd".into())), vec!["msd"]);
        assert_eq!(
            filter_values(&serde_json::json!(["a", "b"])),
            vec!["a", "b"]
        );
        assert!(filter_values(&Value::Null).is_empty());
    }
}
