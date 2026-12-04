use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::handler::Handler;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, on};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    NoContent,
    Json(&'static str),
    File,
}

const JSON_TYPE: &str = "application/json; charset=utf-8";

include!(concat!(env!("OUT_DIR"), "/endpoints.rs"));

impl Kind {
    pub fn empty(self) -> Response {
        match self {
            Self::NoContent => StatusCode::NO_CONTENT.into_response(),
            Self::Json(body) => (
                [(header::CONTENT_TYPE, HeaderValue::from_static(JSON_TYPE))],
                body,
            )
                .into_response(),
            Self::File => StatusCode::NOT_FOUND.into_response(),
        }
    }
}

fn filter(method: &Method) -> MethodFilter {
    MethodFilter::try_from(method.clone()).unwrap_or(MethodFilter::GET)
}

pub struct Routes<S> {
    router: Router<S>,
    taken: HashSet<(Method, &'static str)>,
    paths: Vec<&'static str>,
}

impl<S: Clone + Send + Sync + 'static> Routes<S> {
    pub fn new() -> Self {
        Self {
            router: Router::new(),
            taken: HashSet::new(),
            paths: Vec::new(),
        }
    }

    pub fn add<H, T>(mut self, method: Method, path: &'static str, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        assert!(
            self.taken.insert((method.clone(), path)),
            "the route {method} {path} is already set"
        );
        if method == Method::GET {
            self.taken.insert((Method::HEAD, path));
        }
        self.paths.push(path);
        self.router = self.router.route(path, on(filter(&method), handler));
        self
    }

    pub fn get<H, T>(self, path: &'static str, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        self.add(Method::GET, path, handler)
    }

    pub fn post<H, T>(self, path: &'static str, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        self.add(Method::POST, path, handler)
    }

    pub fn delete<H, T>(self, path: &'static str, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        self.add(Method::DELETE, path, handler)
    }

    pub fn finish(self, state: S) -> Router {
        let mut router = self.router;
        let mut paths = self.paths;
        for (path, method, kind) in ENDPOINTS {
            let method = Method::from_bytes(method.as_bytes()).unwrap_or(Method::GET);
            if self.taken.contains(&(method.clone(), *path)) {
                continue;
            }
            paths.push(path);
            let kind = *kind;
            router = router.route(
                path,
                on(filter(&method), move || async move { kind.empty() }),
            );
        }
        let canon = Arc::new(Canon::new(&paths));
        Router::new()
            .fallback_service(router.with_state(state))
            .layer(axum::middleware::map_request(move |request: Request| {
                let canon = Arc::clone(&canon);
                async move { canon.normalize(request) }
            }))
    }
}

#[derive(Default)]
struct Node {
    literal: HashMap<String, (String, Node)>,
    prefixed: Vec<(String, String, Node)>,
    parameter: Option<Box<Node>>,
}

pub struct Canon {
    root: Node,
}

const ROOT_PATH: &str = "/";
const LEGACY_USERS: &str = "users";
const LEGACY_USER_PARAMETER: &str = "userId";

fn legacy_target(rest: &[&str]) -> Option<String> {
    let lower: Vec<String> = rest.iter().map(|part| part.to_ascii_lowercase()).collect();
    let lower: Vec<&str> = lower.iter().map(String::as_str).collect();
    match (lower.as_slice(), rest) {
        (["configuration"], _) => Some("/Users/Configuration".to_owned()),
        (["groupingoptions"], _) => Some("/UserViews/GroupingOptions".to_owned()),
        (["views"], _) => Some("/UserViews".to_owned()),
        (["items"], _) => Some("/Items".to_owned()),
        (["items", "latest"], _) => Some("/Items/Latest".to_owned()),
        (["items", "resume"], _) => Some("/UserItems/Resume".to_owned()),
        (["items", _], [_, item]) => Some(format!("/Items/{item}")),
        (["items", _, "userdata"], [_, item, _]) => Some(format!("/UserItems/{item}/UserData")),
        (["items", _, "rating"], [_, item, _]) => Some(format!("/UserItems/{item}/Rating")),
        (["items", _, "specialfeatures" | "localtrailers" | "intros"], [_, item, tail]) => {
            Some(format!("/Items/{item}/{tail}"))
        }
        (["playeditems", _], [_, item]) => Some(format!("/UserPlayedItems/{item}")),
        (["favoriteitems", _], [_, item]) => Some(format!("/UserFavoriteItems/{item}")),
        _ => None,
    }
}

fn legacy(path: &str) -> Option<(String, &str)> {
    let parts: Vec<&str> = path.split('/').skip(1).collect();
    match parts.as_slice() {
        [users, user, rest @ ..]
            if users.eq_ignore_ascii_case(LEGACY_USERS) && !user.is_empty() =>
        {
            legacy_target(rest).map(|target| (target, *user))
        }
        _ => None,
    }
}

impl Canon {
    fn new(paths: &[&str]) -> Self {
        let mut root = Node::default();
        for path in paths {
            let mut node = &mut root;
            for segment in path.split('/').skip(1) {
                node = match segment.find('{') {
                    Some(0) => node.parameter.get_or_insert_with(Box::default),
                    Some(start) => {
                        let prefix = &segment[..start];
                        let lower = prefix.to_ascii_lowercase();
                        let index = match node.prefixed.iter().position(|entry| entry.0 == lower) {
                            Some(index) => index,
                            None => {
                                node.prefixed
                                    .push((lower, prefix.to_owned(), Node::default()));
                                node.prefixed.len() - 1
                            }
                        };
                        &mut node.prefixed[index].2
                    }
                    None => {
                        &mut node
                            .literal
                            .entry(segment.to_ascii_lowercase())
                            .or_insert_with(|| (segment.to_owned(), Node::default()))
                            .1
                    }
                };
            }
        }
        Self { root }
    }

    fn canonical(&self, path: &str) -> Option<String> {
        if path == ROOT_PATH || !path.starts_with('/') {
            return None;
        }
        let mut node = Some(&self.root);
        let mut output = String::with_capacity(path.len());
        for segment in path.split('/').skip(1) {
            output.push('/');
            let Some(current) = node else {
                output.push_str(segment);
                continue;
            };
            let lower = segment.to_ascii_lowercase();
            if let Some((canonical, next)) = current.literal.get(&lower) {
                output.push_str(canonical);
                node = Some(next);
            } else if let Some((prefix, canonical, next)) = current
                .prefixed
                .iter()
                .find(|(prefix, ..)| lower.starts_with(prefix.as_str()))
            {
                output.push_str(canonical);
                output.push_str(&segment[prefix.len()..]);
                node = Some(next);
            } else if let Some(next) = &current.parameter {
                output.push_str(segment);
                node = Some(next);
            } else {
                output.push_str(segment);
                node = None;
            }
        }
        (output != path).then_some(output)
    }

    fn normalize(&self, mut request: Request) -> Request {
        let original = request.uri().path();
        let (path, user) = match legacy(original) {
            Some((target, user)) => (target, Some(user.to_owned())),
            None => (original.to_owned(), None),
        };
        let path = self.canonical(&path).unwrap_or(path);
        if user.is_none() && path == original {
            return request;
        }
        let user = user.map(|user| {
            let user = url::form_urlencoded::byte_serialize(user.as_bytes()).collect::<String>();
            format!("{LEGACY_USER_PARAMETER}={user}")
        });
        let query = match (request.uri().query(), user) {
            (Some(query), Some(user)) => Some(format!("{query}&{user}")),
            (query, user) => query.map(str::to_owned).or(user),
        };
        let target = match query {
            Some(query) => format!("{path}?{query}"),
            None => path,
        };
        let mut parts = request.uri().clone().into_parts();
        if let Ok(path_and_query) = target.parse() {
            parts.path_and_query = Some(path_and_query);
            if let Ok(uri) = Uri::from_parts(parts) {
                *request.uri_mut() = uri;
            }
        }
        request
    }
}

#[cfg(test)]
pub fn canonical(paths: &[&str], path: &str) -> Option<String> {
    Canon::new(paths).canonical(path)
}
