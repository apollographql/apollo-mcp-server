use apollo_mcp_registry::http_client::client_builder;
use rmcp::ErrorData;
use rmcp::model::{MetaObject, Resource, ResourceContents};
use serde_json::{Value, json};
use url::Url;

use crate::apps::app::{AppResource, AppResourceSource, AppTarget};
use crate::caching::Caching;

use super::App;

const MCP_MIME_TYPE: &str = "text/html;profile=mcp-app";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResourceOrigin {
    Local,
    Remote,
}

impl ResourceOrigin {
    pub(crate) fn caching(self, configured: Caching) -> Caching {
        match self {
            Self::Local => configured,
            // Remote content can change independently of server configuration.
            Self::Remote => Caching { ttl_ms: 0 },
        }
    }
}

pub(crate) fn attach_resource_mime_type(mut resource: Resource) -> Resource {
    resource.mime_type = Some(MCP_MIME_TYPE.to_string());
    resource
}

pub(crate) async fn get_app_resource(
    apps: &[App],
    request: rmcp::model::ReadResourceRequestParams,
    request_uri: Url,
    app_target: &AppTarget,
    target_named: bool,
    app_name: &str,
) -> Result<(ResourceContents, ResourceOrigin), ErrorData> {
    let Some(app) = apps
        .iter()
        .find(|app| app.name == app_name && app.serves(&request_uri))
    else {
        return Err(ErrorData::resource_not_found(
            format!("Resource not found for URI: {}", request.uri),
            None,
        ));
    };

    let resource_source = match &app.resource {
        AppResource::Targeted(resource) => {
            let (requested, other, name) = match app_target {
                AppTarget::AppsSDK => (&resource.openai, &resource.mcp, "openai"),
                AppTarget::MCPApps => (&resource.mcp, &resource.openai, "mcp"),
            };
            // A target the URL didn't name is only a guess, so an app built for the other target is still served.
            let fallback = if target_named { &None } else { other };
            requested.as_ref().or(fallback.as_ref()).ok_or_else(|| {
                ErrorData::resource_not_found(
                    format!("Invalid apps target: no resource found for {name}"),
                    None,
                )
            })?
        }
        AppResource::Single(app_resource_source) => app_resource_source,
    };

    let (text, origin) = match resource_source {
        AppResourceSource::Local(contents) => (contents.clone(), ResourceOrigin::Local),
        AppResourceSource::Remote(url) => {
            let fetch_error = |err: reqwest::Error| {
                ErrorData::resource_not_found(
                    format!("Failed to fetch resource from {url}: {err}"),
                    None,
                )
            };
            let response = client_builder()
                .build()
                .map_err(fetch_error)?
                .get(url.clone())
                .send()
                .await
                .map_err(fetch_error)?;

            if !response.status().is_success() {
                return Err(ErrorData::resource_not_found(
                    format!(
                        "Failed to fetch resource from {}: received status {}",
                        url,
                        response.status()
                    ),
                    None,
                ));
            }

            let text = response.text().await.map_err(|err| {
                ErrorData::resource_not_found(
                    format!("Failed to read resource body from {}: {err}", url),
                    None,
                )
            })?;
            (text, ResourceOrigin::Remote)
        }
    };

    // Most properties now are listed under _meta.ui.* but some openai specific properties are still at the root
    // So, we will populate both and then nest "ui" into "meta" later in this function
    let mut meta: Option<MetaObject> = None;
    let mut ui: Option<MetaObject> = None;
    if let Some(csp) = &app.csp_settings {
        ui.get_or_insert_with(MetaObject::new).insert(
            "csp".into(),
            json!({
                "connectDomains": csp.connect_domains,
                "resourceDomains": csp.resource_domains,
                "frameDomains": csp.frame_domains,
                "baseUriDomains": csp.base_uri_domains
            }),
        );

        // Openai has a weird bug where it won't merge these settings with the MCP ones... so we just have to set both.
        if matches!(app_target, AppTarget::AppsSDK) {
            meta.get_or_insert_with(MetaObject::new).insert(
                "openai/widgetCSP".into(),
                json!({
                    "connect_domains": csp.connect_domains,
                    "resource_domains": csp.resource_domains,
                    "frame_domains": csp.frame_domains,
                    "redirect_domains": csp.redirect_domains
                }),
            );
        }
    }

    if let Some(widget_settings) = &app.widget_settings {
        if let Some(description) = &widget_settings.description
            && matches!(app_target, AppTarget::AppsSDK)
        {
            meta.get_or_insert_with(MetaObject::new).insert(
                "openai/widgetDescription".into(),
                serde_json::to_value(description).unwrap_or_default(),
            );
        }

        if let Some(domain) = &widget_settings.domain {
            ui.get_or_insert_with(MetaObject::new).insert(
                "domain".into(),
                serde_json::to_value(domain).unwrap_or_default(),
            );
        }

        if let Some(prefers_border) = &widget_settings.prefers_border {
            ui.get_or_insert_with(MetaObject::new).insert(
                "prefersBorder".into(),
                serde_json::to_value(prefers_border).unwrap_or_default(),
            );

            // ChatGPT currently ignores _meta.ui.prefersBorder, so we set
            // this field to ensure this setting is honored
            if matches!(app_target, AppTarget::AppsSDK) {
                meta.get_or_insert_with(MetaObject::new).insert(
                    "openai/widgetPrefersBorder".into(),
                    serde_json::to_value(prefers_border).unwrap_or_default(),
                );
            }
        }
    }

    if let Some(ui) = ui {
        meta.get_or_insert_with(MetaObject::new)
            .insert("ui".into(), Value::Object(ui.0));
    }

    Ok((
        ResourceContents::TextResourceContents {
            uri: request.uri,
            mime_type: Some(MCP_MIME_TYPE.to_string()),
            text,
            meta,
        },
        origin,
    ))
}

#[cfg(test)]
mod tests {
    use rmcp::model::Extensions;

    use crate::apps::app::TargetedAppResource;
    use crate::apps::manifest::{CSPSettings, WidgetSettings};

    use super::*;

    #[rstest::rstest]
    #[case::single_local(false, AppTarget::AppsSDK, ResourceOrigin::Local)]
    #[case::single_remote(false, AppTarget::MCPApps, ResourceOrigin::Remote)]
    #[case::targeted_local(true, AppTarget::AppsSDK, ResourceOrigin::Local)]
    #[case::targeted_remote(true, AppTarget::MCPApps, ResourceOrigin::Remote)]
    #[tokio::test]
    async fn reports_selected_resource_origin(
        #[case] targeted: bool,
        #[case] target: AppTarget,
        #[case] expected: ResourceOrigin,
    ) {
        let mut server = mockito::Server::new_async().await;
        let remote_request = server
            .mock("GET", "/app")
            .with_body("remote content")
            .expect(if expected == ResourceOrigin::Remote {
                1
            } else {
                0
            })
            .create_async()
            .await;
        let local = AppResourceSource::Local("local content".into());
        let remote = AppResourceSource::Remote(format!("{}/app", server.url()).parse().unwrap());
        let resource = if targeted {
            AppResource::Targeted(TargetedAppResource {
                openai: Some(local),
                mcp: Some(remote),
            })
        } else {
            AppResource::Single(match expected {
                ResourceOrigin::Local => local,
                ResourceOrigin::Remote => remote,
            })
        };
        let app = App {
            name: "TestApp".into(),
            description: None,
            resource,
            csp_settings: None,
            widget_settings: None,
            uri: "ui://widget/TestApp".parse().unwrap(),
            tools: vec![],
            prefetch_operations: vec![],
        };
        let (contents, origin) = get_app_resource(
            &[app],
            rmcp::model::ReadResourceRequestParams::new("ui://widget/TestApp"),
            "ui://widget/TestApp".parse().unwrap(),
            &target,
            true,
            "TestApp",
        )
        .await
        .unwrap();
        let ResourceContents::TextResourceContents { text, .. } = contents else {
            panic!("expected text resource");
        };
        assert_eq!(origin, expected);
        assert_eq!(
            text,
            match expected {
                ResourceOrigin::Local => "local content",
                ResourceOrigin::Remote => "remote content",
            }
        );
        remote_request.assert_async().await;
    }

    #[rstest::rstest]
    #[case::local(ResourceOrigin::Local, 60_000)]
    #[case::remote(ResourceOrigin::Remote, 0)]
    fn only_local_resources_use_configured_ttl(
        #[case] origin: ResourceOrigin,
        #[case] expected: u64,
    ) {
        assert_eq!(origin.caching(Caching { ttl_ms: 60_000 }).ttl_ms, expected);
    }

    #[test]
    fn attach_correct_mime_type() {
        let resource = Resource::new("ui://test", "TestResource");

        let result = attach_resource_mime_type(resource);

        assert_eq!(
            result.mime_type,
            Some("text/html;profile=mcp-app".to_string())
        );
    }

    #[test]
    fn errors_when_invalid_target_provided() {
        let mut extensions = Extensions::new();
        let request = axum::http::Request::builder()
            .uri("http://localhost?appTarget=lol")
            .body(())
            .unwrap();
        let (parts, _) = request.into_parts();
        extensions.insert(parts);
        let app_target = AppTarget::try_from((extensions, None));

        assert!(app_target.is_err());
        assert_eq!(
            app_target.err().unwrap().message,
            "App target lol not recognized. Valid values are 'openai' or 'mcp'."
        )
    }

    #[tokio::test]
    async fn get_app_resource_returns_openai_format_when_target_is_openai() {
        let app = App {
            name: "TestApp".to_string(),
            description: None,
            resource: AppResource::Single(AppResourceSource::Local("test content".to_string())),
            csp_settings: Some(CSPSettings {
                connect_domains: Some(vec!["connect.example.com".to_string()]),
                resource_domains: Some(vec!["resource.example.com".to_string()]),
                frame_domains: Some(vec!["frame.example.com".to_string()]),
                redirect_domains: Some(vec!["redirect.example.com".to_string()]),
                base_uri_domains: Some(vec!["base.example.com".to_string()]),
            }),
            widget_settings: Some(WidgetSettings {
                description: Some("Test description".to_string()),
                domain: Some("example.com".to_string()),
                prefers_border: Some(true),
            }),
            uri: "ui://widget/TestApp#hash123".parse().unwrap(),
            tools: vec![],
            prefetch_operations: vec![],
        };

        let result = get_app_resource(
            &[app],
            rmcp::model::ReadResourceRequestParams::new("ui://widget/TestApp"),
            "ui://widget/TestApp".parse().unwrap(),
            &AppTarget::AppsSDK,
            true,
            "TestApp",
        )
        .await
        .unwrap();

        let ResourceContents::TextResourceContents {
            mime_type, meta, ..
        } = result.0
        else {
            unreachable!()
        };
        assert_eq!(mime_type, Some("text/html;profile=mcp-app".to_string()));

        let meta = meta.unwrap();
        let csp = meta.get("openai/widgetCSP").unwrap();
        assert!(csp.get("connect_domains").is_some());
        assert!(csp.get("resource_domains").is_some());
        assert!(csp.get("frame_domains").is_some());
        assert!(csp.get("redirect_domains").is_some());
        // OpenAI-specific description should be at root
        assert!(meta.get("openai/widgetDescription").is_some());
        assert!(meta.get("openai/widgetPrefersBorder").is_some());
        // ui nesting should contain the common properties
        let ui_meta = meta.get("ui").unwrap();
        let ui_csp = ui_meta.get("csp").unwrap();
        assert!(ui_csp.get("connectDomains").is_some());
        assert!(ui_csp.get("resourceDomains").is_some());
        assert!(ui_csp.get("frameDomains").is_some());
        assert!(ui_csp.get("baseUriDomains").is_some());
        assert!(ui_meta.get("domain").is_some());
        assert!(ui_meta.get("prefersBorder").is_some());
    }

    #[tokio::test]
    async fn get_app_resource_returns_mcp_format_when_target_is_mcp() {
        let app = App {
            name: "TestApp".to_string(),
            description: None,
            resource: AppResource::Single(AppResourceSource::Local("test content".to_string())),
            csp_settings: Some(CSPSettings {
                connect_domains: Some(vec!["connect.example.com".to_string()]),
                resource_domains: Some(vec!["resource.example.com".to_string()]),
                frame_domains: Some(vec!["frame.example.com".to_string()]),
                redirect_domains: Some(vec!["redirect.example.com".to_string()]),
                base_uri_domains: Some(vec!["base.example.com".to_string()]),
            }),
            widget_settings: Some(WidgetSettings {
                description: Some("Test description".to_string()),
                domain: Some("example.com".to_string()),
                prefers_border: Some(true),
            }),
            uri: "ui://widget/TestApp#hash123".parse().unwrap(),
            tools: vec![],
            prefetch_operations: vec![],
        };

        let result = get_app_resource(
            &[app],
            rmcp::model::ReadResourceRequestParams::new("ui://widget/TestApp"),
            "ui://widget/TestApp".parse().unwrap(),
            &AppTarget::MCPApps,
            true,
            "TestApp",
        )
        .await
        .unwrap();

        let ResourceContents::TextResourceContents {
            mime_type, meta, ..
        } = result.0
        else {
            unreachable!()
        };
        assert_eq!(mime_type, Some("text/html;profile=mcp-app".to_string()));

        let meta = meta.unwrap();
        // MCPApps should have ui nesting
        let ui_meta = meta.get("ui").unwrap();
        // MCPApps CSP uses camelCase keys and includes baseUriDomains (not redirectDomains)
        let csp = ui_meta.get("csp").unwrap();
        assert!(csp.get("connectDomains").is_some());
        assert!(csp.get("resourceDomains").is_some());
        assert!(csp.get("frameDomains").is_some());
        assert!(csp.get("baseUriDomains").is_some());
        assert!(csp.get("redirectDomains").is_none());
        assert!(ui_meta.get("domain").is_some());
        assert!(ui_meta.get("prefersBorder").is_some());
        // MCPApps should not have description
        assert!(ui_meta.get("description").is_none());
        // MCPApps should not have openai-specific root meta keys
        assert!(meta.get("openai/widgetPrefersBorder").is_none());
    }

    #[rstest::rstest]
    #[case::mcp(AppTarget::MCPApps)]
    #[case::openai(AppTarget::AppsSDK)]
    #[tokio::test]
    async fn get_app_resource_omits_ui_meta_without_ui_settings(#[case] target: AppTarget) {
        let app = App {
            name: "TestApp".to_string(),
            description: None,
            resource: AppResource::Single(AppResourceSource::Local("test content".to_string())),
            csp_settings: None,
            widget_settings: None,
            uri: "ui://widget/TestApp#hash123".parse().unwrap(),
            tools: vec![],
            prefetch_operations: vec![],
        };

        let result = get_app_resource(
            &[app],
            rmcp::model::ReadResourceRequestParams::new("ui://widget/TestApp"),
            "ui://widget/TestApp".parse().unwrap(),
            &target,
            true,
            "TestApp",
        )
        .await
        .unwrap();

        let ResourceContents::TextResourceContents { meta, .. } = result.0 else {
            unreachable!()
        };
        // MCP Apps requires `_meta.ui` to be an object when present.
        assert!(meta.is_none(), "{meta:?}");
    }

    #[rstest::rstest]
    #[case::path("ui://widget/NonExistent")]
    #[case::host("ui://other/TestApp")]
    #[case::scheme("https://widget/TestApp")]
    #[case::query("ui://widget/TestApp?page=2")]
    #[tokio::test]
    async fn get_app_resource_returns_error_for_nonexistent_resource(#[case] uri: &str) {
        let app = App {
            name: "TestApp".to_string(),
            description: None,
            resource: AppResource::Single(AppResourceSource::Local("test content".to_string())),
            csp_settings: None,
            widget_settings: None,
            uri: "ui://widget/TestApp#hash123".parse().unwrap(),
            tools: vec![],
            prefetch_operations: vec![],
        };

        let result = get_app_resource(
            &[app],
            rmcp::model::ReadResourceRequestParams::new(uri),
            uri.parse().unwrap(),
            &AppTarget::AppsSDK,
            true,
            "TestApp",
        )
        .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn get_app_resource_returns_error_for_wrong_app_name() {
        let app = App {
            name: "TestApp".to_string(),
            description: None,
            resource: AppResource::Single(AppResourceSource::Local("test content".to_string())),
            csp_settings: None,
            widget_settings: None,
            uri: "ui://widget/TestApp#hash123".parse().unwrap(),
            tools: vec![],
            prefetch_operations: vec![],
        };

        let result = get_app_resource(
            &[app],
            rmcp::model::ReadResourceRequestParams::new("ui://widget/TestApp"),
            "ui://widget/TestApp".parse().unwrap(),
            &AppTarget::AppsSDK,
            true,
            "WrongApp",
        )
        .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn should_return_openai_content_when_targeted_resource_and_target_is_openai() {
        let app = App {
            name: "TestApp".to_string(),
            description: None,
            resource: AppResource::Targeted(TargetedAppResource {
                openai: Some(AppResourceSource::Local("openai content".to_string())),
                mcp: Some(AppResourceSource::Local("mcp content".to_string())),
            }),
            csp_settings: None,
            widget_settings: None,
            uri: "ui://widget/TestApp#hash123".parse().unwrap(),
            tools: vec![],
            prefetch_operations: vec![],
        };

        let result = get_app_resource(
            &[app],
            rmcp::model::ReadResourceRequestParams::new("ui://widget/TestApp"),
            "ui://widget/TestApp".parse().unwrap(),
            &AppTarget::AppsSDK,
            true,
            "TestApp",
        )
        .await
        .unwrap();

        let ResourceContents::TextResourceContents { text, .. } = result.0 else {
            unreachable!()
        };
        assert_eq!(text, "openai content");
    }

    #[tokio::test]
    async fn should_return_mcp_content_when_targeted_resource_and_target_is_mcp() {
        let app = App {
            name: "TestApp".to_string(),
            description: None,
            resource: AppResource::Targeted(TargetedAppResource {
                openai: Some(AppResourceSource::Local("openai content".to_string())),
                mcp: Some(AppResourceSource::Local("mcp content".to_string())),
            }),
            csp_settings: None,
            widget_settings: None,
            uri: "ui://widget/TestApp#hash123".parse().unwrap(),
            tools: vec![],
            prefetch_operations: vec![],
        };

        let result = get_app_resource(
            &[app],
            rmcp::model::ReadResourceRequestParams::new("ui://widget/TestApp"),
            "ui://widget/TestApp".parse().unwrap(),
            &AppTarget::MCPApps,
            true,
            "TestApp",
        )
        .await
        .unwrap();

        let ResourceContents::TextResourceContents { text, .. } = result.0 else {
            unreachable!()
        };
        assert_eq!(text, "mcp content");
    }

    #[rstest::rstest]
    #[case::named_openai_on_mcp_only(false, AppTarget::AppsSDK, true, None)]
    #[case::named_mcp_on_openai_only(true, AppTarget::MCPApps, true, None)]
    #[case::guessed_openai_on_mcp_only(false, AppTarget::AppsSDK, false, Some("mcp content"))]
    #[case::guessed_mcp_on_openai_only(true, AppTarget::MCPApps, false, Some("openai content"))]
    #[tokio::test]
    async fn single_target_app_is_served_unless_url_names_the_other_target(
        #[case] openai_only: bool,
        #[case] target: AppTarget,
        #[case] target_named: bool,
        #[case] expected: Option<&str>,
    ) {
        let openai = AppResourceSource::Local("openai content".to_string());
        let mcp = AppResourceSource::Local("mcp content".to_string());
        let app = App {
            name: "TestApp".to_string(),
            description: None,
            resource: AppResource::Targeted(TargetedAppResource {
                openai: openai_only.then_some(openai),
                mcp: (!openai_only).then_some(mcp),
            }),
            csp_settings: None,
            widget_settings: None,
            uri: "ui://widget/TestApp#hash123".parse().unwrap(),
            tools: vec![],
            prefetch_operations: vec![],
        };

        let result = get_app_resource(
            &[app],
            rmcp::model::ReadResourceRequestParams::new("ui://widget/TestApp"),
            "ui://widget/TestApp".parse().unwrap(),
            &target,
            target_named,
            "TestApp",
        )
        .await;

        let text = result.ok().map(|(contents, _)| match contents {
            ResourceContents::TextResourceContents { text, .. } => text,
            _ => unreachable!(),
        });
        assert_eq!(text.as_deref(), expected);
    }
}
