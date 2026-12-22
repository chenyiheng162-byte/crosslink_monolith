//! Compatibility fixes for JSON-RPC remote procedure calls.
//!
//! These fixes are applied at the JSON-RPC call level,
//! after the RPC request is parsed and split into calls.

use jsonrpsee::{
    server::middleware::rpc::{layer::ResponseFuture, RpcServiceT},
    MethodResponse,
};
use jsonrpsee_types::ErrorObject;

/// JSON-RPC [`FixRpcResponseMiddleware`] with compatibility workarounds.
///
/// This middleware makes the following changes to JSON-RPC calls:
///
/// ## Make RPC framework response codes match `zcashd`
///
/// [`jsonrpsee_types`] returns specific error codes while parsing requests:
/// <https://docs.rs/jsonrpsee-types/latest/jsonrpsee_types/error/enum.ErrorCode.html>
///
/// But these codes are different from `zcashd`, and some RPC clients rely on the exact code.
/// Specifically, the [`jsonrpsee_types::error::INVALID_PARAMS_CODE`] is different:
/// <https://docs.rs/jsonrpsee-types/latest/jsonrpsee_types/error/constant.INVALID_PARAMS_CODE.html>
#[derive(Clone)]
pub struct FixRpcResponseMiddleware<S> {
    service: S,
}

impl<S> FixRpcResponseMiddleware<S> {
    /// Create a new `FixRpcResponseMiddleware` with the given `service`.
    pub fn new(service: S) -> Self {
        Self { service }
    }
}

impl<'a, S> RpcServiceT<'a> for FixRpcResponseMiddleware<S>
where
    S: RpcServiceT<'a> + Send + Sync + Clone + 'static,
{
    type Future = ResponseFuture<futures::future::BoxFuture<'a, jsonrpsee::MethodResponse>>;

    fn call(&self, request: jsonrpsee::types::Request<'a>) -> Self::Future {
        let service = self.service.clone();
        ResponseFuture::future(Box::pin(async move {
            let response = service.call(request).await;
            if response.is_error() {
                let original_error_code = response
                    .as_error_code()
                    .expect("response should have an error code");
                if original_error_code == jsonrpsee_types::ErrorCode::InvalidParams.code() {
                    let new_error_code = crate::server::error::LegacyCode::Misc.into();
                    tracing::debug!(
                        "Replacing RPC error: {original_error_code} with {new_error_code}"
                    );
                    let json: serde_json::Value =
                        serde_json::from_str(response.into_parts().0.as_str())
                            .expect("response string should be valid json");
                    let id = match &json["id"] {
                        serde_json::Value::Null => Some(jsonrpsee::types::Id::Null),
                        serde_json::Value::Number(n) => {
                            n.as_u64().map(jsonrpsee::types::Id::Number)
                        }
                        serde_json::Value::String(s) => Some(jsonrpsee::types::Id::Str(s.into())),
                        _ => None,
                    }
                    .expect("response json should have an id");

                    let error = &json["error"];
                    return MethodResponse::error(
                        id,
                        ErrorObject::owned(
                            new_error_code,
                            error["message"].as_str().unwrap_or("Invalid params"),
                            // The reason the parameters were rejected, such as a serde error.
                            error.get("data"),
                        ),
                    );
                }
            }
            response
        }))
    }
}

#[cfg(test)]
mod tests {
    use futures::FutureExt;
    use jsonrpsee_types::{ErrorCode, Id, Request};

    use super::*;

    /// A service which fails every call with `InvalidParams` and the given `data`.
    #[derive(Clone)]
    struct Rejects(Option<&'static str>);

    impl<'a> RpcServiceT<'a> for Rejects {
        type Future = futures::future::Ready<MethodResponse>;

        fn call(&self, request: Request<'a>) -> Self::Future {
            let code = ErrorCode::InvalidParams.code();
            futures::future::ready(MethodResponse::error(
                request.id,
                ErrorObject::owned(code, "Invalid params", self.0),
            ))
        }
    }

    /// The rewritten error returned for an `InvalidParams` failure with `data`.
    fn rewritten_error(data: Option<&'static str>) -> serde_json::Value {
        let request = Request::new("method".into(), None, Id::Number(7));
        let response = FixRpcResponseMiddleware::new(Rejects(data))
            .call(request)
            .now_or_never()
            .expect("the mock service is always ready");
        let json: serde_json::Value = serde_json::from_str(&response.into_parts().0)
            .expect("response string should be valid json");

        assert_eq!(json["id"], 7);
        json["error"].clone()
    }

    #[test]
    fn invalid_params_rewrite_keeps_error_data() {
        assert_eq!(
            rewritten_error(Some("invalid finalizer address")),
            serde_json::json!({
                "code": -1,
                "message": "Invalid params",
                "data": "invalid finalizer address",
            })
        );
        assert_eq!(
            rewritten_error(None),
            serde_json::json!({ "code": -1, "message": "Invalid params" })
        );
    }
}
