// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! Task-level multi-LLM routing (G13, `editions/company/app/llm_router.py`,
//! docs/spec/company-service.md §6).
//!
//! The database (`005_llm_routing.sql`) is the policy source of truth; this module applies the
//! same rule in the request path so a provider failure falls back to the standard model
//! without changing the owner/assistant context, and a usage-billing model is never called
//! without an approved positive cap. Credentials are absent: the caller's `call` resolves them.
//!
//! The ADR 0001 governance API (`/company/api/v1/route`, R3-c) re-checks the database decision
//! with [`Model::usable`], and so does the LLM gateway (ADR 0001 R4, `service::llm_gateway`),
//! which applies the same one-fallback rule itself because it relays streams; the [`Router`]
//! interface stays for the unit tests that pin the rule.
#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub id: String,
    pub provider: String,
    pub name: String,
    pub tier: String,
    pub billing_mode: String,
    pub monthly_cap: f64,
    pub month_spend: f64,
    pub approved: bool,
}

impl Model {
    /// `Model.usable()`: (usable, reason).
    pub fn usable(&self) -> (bool, &'static str) {
        if self.tier != "standard" && self.tier != "premium" {
            return (false, "invalid_tier");
        }
        if self.billing_mode == "flat" {
            return (true, "flat_billing");
        }
        if self.billing_mode != "usage" {
            return (false, "invalid_billing_mode");
        }
        if !self.approved || self.monthly_cap <= 0.0 {
            return (false, "billing_not_approved");
        }
        if self.month_spend >= self.monthly_cap {
            return (false, "cap_exceeded");
        }
        (true, "usage_approved")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    pub task: String,
    pub primary: Model,
    pub fallback: Option<Model>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RouteResult<C, O> {
    pub model_id: String,
    pub provider: String,
    pub model_name: String,
    pub context: C,
    pub output: O,
    pub fallback_used: bool,
    pub reason: String,
    pub attempted: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingError {
    /// `RouteUnavailable(reason)`: no route, or no billable model can serve the task.
    Unavailable(String),
    /// The primary call failed and there is no usable fallback (`RoutingError`). The provider
    /// error text is not kept: it may echo request content.
    CallFailed,
}

/// The provider call; it resolves the credential itself.
pub type Call<'a, C, O, E> = Box<dyn FnMut(&Model, &C) -> Result<O, E> + 'a>;

pub struct Router<'a, C, O, E> {
    pub routes: HashMap<String, Route>,
    pub models: HashMap<String, Model>,
    pub call: Call<'a, C, O, E>,
}

impl<C: Clone, O, E> Router<'_, C, O, E> {
    fn resolve(&self, task: &str) -> Result<Route, RoutingError> {
        self.routes
            .get(task)
            .or_else(|| self.routes.get("default"))
            .cloned()
            .ok_or_else(|| RoutingError::Unavailable("route_missing".into()))
    }

    fn model(&self, model: &Model) -> Model {
        self.models
            .get(&model.id)
            .cloned()
            .unwrap_or_else(|| model.clone())
    }

    fn result(
        model: &Model,
        context: &C,
        output: O,
        fallback: bool,
        reason: &str,
        attempted: Vec<String>,
    ) -> RouteResult<C, O> {
        RouteResult {
            model_id: model.id.clone(),
            provider: model.provider.clone(),
            model_name: model.name.clone(),
            context: context.clone(),
            output,
            fallback_used: fallback,
            reason: reason.to_owned(),
            attempted,
        }
    }

    /// `Router.run(task, context)`.
    pub fn run(&mut self, task: &str, context: &C) -> Result<RouteResult<C, O>, RoutingError> {
        let route = self.resolve(task)?;
        let primary = self.model(&route.primary);
        let (usable, reason) = primary.usable();
        if usable {
            let mut attempts = vec![primary.id.clone()];
            return match (self.call)(&primary, context) {
                Ok(output) => Ok(Self::result(
                    &primary,
                    context,
                    output,
                    false,
                    "primary_available",
                    attempts,
                )),
                Err(_) => {
                    let fallback = route.fallback.as_ref().ok_or(RoutingError::CallFailed)?;
                    let fallback = self.model(fallback);
                    if !fallback.usable().0 {
                        return Err(RoutingError::CallFailed);
                    }
                    attempts.push(fallback.id.clone());
                    let output =
                        (self.call)(&fallback, context).map_err(|_| RoutingError::CallFailed)?;
                    Ok(Self::result(
                        &fallback,
                        context,
                        output,
                        true,
                        "provider_error",
                        attempts,
                    ))
                }
            };
        }
        let fallback = route
            .fallback
            .as_ref()
            .ok_or_else(|| RoutingError::Unavailable(reason.into()))?;
        let fallback = self.model(fallback);
        if !fallback.usable().0 {
            return Err(RoutingError::Unavailable(reason.into()));
        }
        let output = (self.call)(&fallback, context).map_err(|_| RoutingError::CallFailed)?;
        Ok(Self::result(
            &fallback,
            context,
            output,
            true,
            reason,
            vec![fallback.id.clone()],
        ))
    }
}

#[cfg(test)]
mod tests {
    //! The assertions of `bootstrap/tests/company-c16-smoke.sh` (router part), one to one.
    use super::*;
    use std::cell::RefCell;

    #[allow(clippy::too_many_arguments)] // the eight fields of the Python dataclass, in order
    fn model(
        id: &str,
        provider: &str,
        name: &str,
        tier: &str,
        billing: &str,
        cap: f64,
        spend: f64,
        approved: bool,
    ) -> Model {
        Model {
            id: id.into(),
            provider: provider.into(),
            name: name.into(),
            tier: tier.into(),
            billing_mode: billing.into(),
            monthly_cap: cap,
            month_spend: spend,
            approved,
        }
    }

    type Ctx = Vec<(&'static str, &'static str)>;

    fn owner() -> Ctx {
        vec![("owner", "owner-a")]
    }

    fn routes(standard: &Model, premium: &Model) -> HashMap<String, Route> {
        HashMap::from([
            (
                "default".into(),
                Route {
                    task: "default".into(),
                    primary: standard.clone(),
                    fallback: None,
                },
            ),
            (
                "complex".into(),
                Route {
                    task: "complex".into(),
                    primary: premium.clone(),
                    fallback: Some(standard.clone()),
                },
            ),
        ])
    }

    #[test]
    fn router_matches_c16_smoke() {
        let standard = model(
            "std",
            "opencode-go",
            "kimi-k2",
            "standard",
            "flat",
            0.0,
            0.0,
            true,
        );
        let premium = model(
            "prem", "openai", "gpt-5.2", "premium", "usage", 5.0, 0.0, true,
        );
        let models = |prem: &Model| {
            HashMap::from([
                ("std".to_owned(), standard.clone()),
                ("prem".to_owned(), prem.clone()),
            ])
        };

        let calls: RefCell<Vec<(String, Ctx)>> = RefCell::new(Vec::new());
        let mut router: Router<Ctx, String, &str> = Router {
            routes: routes(&standard, &premium),
            models: models(&premium),
            call: Box::new(|m: &Model, c: &Ctx| {
                calls.borrow_mut().push((m.id.clone(), c.clone()));
                Ok(format!("answer:{}", m.id))
            }),
        };
        let result = router.run("complex", &owner()).expect("route");
        assert!(result.model_id == "prem" && !result.fallback_used);
        assert_eq!(result.context, owner());
        drop(router);
        assert_eq!(*calls.borrow(), vec![("prem".to_owned(), owner())]);

        calls.borrow_mut().clear();
        let mut router: Router<Ctx, String, &str> = Router {
            routes: routes(&standard, &premium),
            models: models(&premium),
            call: Box::new(|m: &Model, c: &Ctx| {
                calls.borrow_mut().push((m.id.clone(), c.clone()));
                if m.id == "prem" {
                    return Err("provider timeout");
                }
                Ok(format!("answer:{}", m.id))
            }),
        };
        let result = router.run("complex", &owner()).expect("route");
        assert!(result.model_id == "std" && result.fallback_used);
        assert!(result.reason == "provider_error" && result.context == owner());
        drop(router);
        assert_eq!(
            *calls.borrow(),
            vec![("prem".to_owned(), owner()), ("std".to_owned(), owner())]
        );

        let ok = |m: &Model, _: &Ctx| -> Result<String, &str> { Ok(format!("answer:{}", m.id)) };
        // A usage model cannot be selected without an approved cap or after the cap is spent.
        let unapproved = model(
            "prem", "openai", "gpt-5.2", "premium", "usage", 5.0, 0.0, false,
        );
        let mut router = Router {
            routes: routes(&standard, &premium),
            models: models(&unapproved),
            call: Box::new(ok),
        };
        let result = router.run("complex", &owner()).expect("route");
        assert!(result.model_id == "std" && result.fallback_used);
        assert_eq!(result.reason, "billing_not_approved");

        let spent = model(
            "prem", "openai", "gpt-5.2", "premium", "usage", 5.0, 5.0, true,
        );
        let mut router = Router {
            routes: routes(&standard, &premium),
            models: models(&spent),
            call: Box::new(ok),
        };
        let result = router.run("complex", &owner()).expect("route");
        assert!(result.model_id == "std" && result.reason == "cap_exceeded");

        // With no usable model the router refuses instead of inventing a route.
        let mut router = Router {
            routes: HashMap::from([(
                "default".into(),
                Route {
                    task: "default".into(),
                    primary: unapproved.clone(),
                    fallback: None,
                },
            )]),
            models: HashMap::from([("prem".to_owned(), unapproved.clone())]),
            call: Box::new(ok),
        };
        assert!(matches!(
            router.run("default", &owner()),
            Err(RoutingError::Unavailable(_))
        ));

        let mut router = Router {
            routes: routes(&standard, &premium),
            models: models(&premium),
            call: Box::new(ok),
        };
        let result = router.run("missing", &owner()).expect("route");
        assert!(result.model_id == "std" && !result.fallback_used);
        assert_eq!(result.reason, "primary_available");
    }

    #[test]
    fn usable_reasons() {
        assert_eq!(
            model("x", "p", "n", "gold", "flat", 0.0, 0.0, true).usable(),
            (false, "invalid_tier")
        );
        assert_eq!(
            model("x", "p", "n", "standard", "seat", 0.0, 0.0, true).usable(),
            (false, "invalid_billing_mode")
        );
        assert_eq!(
            model("x", "p", "n", "premium", "usage", 0.0, 0.0, true).usable(),
            (false, "billing_not_approved")
        );
        assert_eq!(
            model("x", "p", "n", "premium", "usage", 5.0, 1.0, true).usable(),
            (true, "usage_approved")
        );
        assert_eq!(
            model("x", "p", "n", "standard", "flat", 0.0, 0.0, false).usable(),
            (true, "flat_billing")
        );
    }

    #[test]
    fn no_route_at_all() {
        let mut router: Router<Ctx, String, &str> = Router {
            routes: HashMap::new(),
            models: HashMap::new(),
            call: Box::new(|_, _| Ok(String::new())),
        };
        assert_eq!(
            router.run("x", &owner()).err(),
            Some(RoutingError::Unavailable("route_missing".into()))
        );
    }
}
