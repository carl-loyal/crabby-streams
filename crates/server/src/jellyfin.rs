use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use crabby_auth::{Auth, Authenticated, Error, Status, Transport};
use crabby_store::{Device, User};
use serde_json::{Value, json};

use crate::browser;
use crate::ids;
use crate::listen::LimitedBody;
use crate::web::{self, iso8601, now};

const MAX_QUICK_CONNECT_BODY: usize = 4 * 1024;
const AUTHENTICATION_PROVIDER: &str =
    "Jellyfin.Server.Implementations.Users.DefaultAuthenticationProvider";
const PASSWORD_RESET_PROVIDER: &str =
    "Jellyfin.Server.Implementations.Users.DefaultPasswordResetProvider";

pub type Shared<T> = State<Arc<Auth<T>>>;

fn status_code(error: &Error) -> StatusCode {
    match error {
        Error::UnknownCode => StatusCode::NOT_FOUND,
        Error::NotAuthorized => StatusCode::UNAUTHORIZED,
        Error::TooManyAttempts | Error::Busy => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub fn failure(error: &Error) -> Response {
    let status = status_code(error);
    if status == StatusCode::INTERNAL_SERVER_ERROR {
        eprintln!("{}: {error}", crate::NAME);
    }
    status.into_response()
}

fn configuration_dto() -> Value {
    json!({
            "PlayDefaultAudioTrack": true,
            "SubtitleLanguagePreference": "",
            "DisplayMissingEpisodes": false,
            "GroupedFolders": [],
            "SubtitleMode": "Default",
            "DisplayCollectionsView": false,
            "EnableLocalPassword": false,
            "OrderedViews": [],
            "LatestItemsExcludes": [],
            "MyMediaExcludes": [],
            "HidePlayedInLatest": true,
            "RememberAudioSelections": true,
            "RememberSubtitleSelections": true,
            "EnableNextEpisodeAutoPlay": true,
    })
}

fn policy_dto() -> Value {
    json!({
            "IsAdministrator": false,
            "IsHidden": true,
            "IsDisabled": false,
            "EnableRemoteAccess": true,
            "EnableMediaPlayback": true,
            "EnableAudioPlaybackTranscoding": true,
            "EnableVideoPlaybackTranscoding": true,
            "EnablePlaybackRemuxing": true,
            "EnableContentDeletion": false,
            "EnableContentDownloading": false,
            "EnableAllFolders": true,
            "EnableAllDevices": true,
            "EnableAllChannels": true,
            "EnablePublicSharing": false,
            "EnableRemoteControlOfOtherUsers": false,
            "EnableSharedDeviceControl": false,
            "EnableLiveTvAccess": false,
            "EnableLiveTvManagement": false,
            "EnableUserPreferenceAccess": true,
            "EnableSyncTranscoding": false,
            "EnableMediaConversion": false,
            "EnableCollectionManagement": false,
            "EnableSubtitleManagement": false,
            "EnableLyricManagement": false,
            "ForceRemoteSourceTranscoding": false,
            "InvalidLoginAttemptCount": 0,
            "LoginAttemptsBeforeLockout": -1,
            "MaxActiveSessions": 0,
            "RemoteClientBitrateLimit": 0,
            "SyncPlayAccess": "None",
            "AuthenticationProviderId": AUTHENTICATION_PROVIDER,
            "PasswordResetProviderId": PASSWORD_RESET_PROVIDER,
            "BlockedTags": [],
            "AllowedTags": [],
            "BlockUnratedItems": [],
            "EnabledDevices": [],
            "EnabledChannels": [],
            "EnabledFolders": [],
            "BlockedMediaFolders": [],
            "BlockedChannels": [],
            "AccessSchedules": [],
    })
}

pub fn user_dto(user: &User) -> Value {
    json!({
        "Name": user.name,
        "ServerId": ids::server(),
        "Id": ids::user(user),
        "HasPassword": false,
        "HasConfiguredPassword": false,
        "HasConfiguredEasyPassword": false,
        "EnableAutoLogin": false,
        "LastLoginDate": user.refreshed_at.map(iso8601),
        "LastActivityDate": user.refreshed_at.map(iso8601),
        "Configuration": configuration_dto(),
        "Policy": policy_dto(),
    })
}

fn session_dto(user: &User, device: &Device) -> Value {
    json!({
        "Id": ids::session(user, &device.device_id),
        "UserId": ids::user(user),
        "UserName": user.name,
        "Client": device.client,
        "DeviceId": device.device_id,
        "DeviceName": device.name,
        "ApplicationVersion": device.version,
        "LastActivityDate": iso8601(device.last_seen),
        "LastPlaybackCheckIn": iso8601(device.last_seen),
        "ServerId": ids::server(),
        "IsActive": true,
        "SupportsMediaControl": false,
        "SupportsRemoteControl": false,
        "HasCustomDeviceName": false,
        "PlayableMediaTypes": [],
        "AdditionalUsers": [],
        "NowPlayingQueue": [],
        "SupportedCommands": [],
    })
}

fn quick_connect_dto(status: &Status) -> Value {
    json!({
        "Authenticated": status.authorized,
        "Secret": status.secret,
        "Code": status.code,
        "DeviceId": status.client.device_id,
        "DeviceName": status.client.device_name,
        "AppName": status.client.app_name,
        "AppVersion": status.client.app_version,
        "DateAdded": iso8601(status.created),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binding {
    Device,
    Token,
}

const DEVICE_PARAMETER: &str = "deviceid";

pub fn authenticated<T: Transport>(
    auth: &Auth<T>,
    headers: &HeaderMap,
    uri: &Uri,
    binding: Binding,
) -> Option<(User, Device)> {
    let (authorization, token) = web::token(headers, uri);
    let (user, device) = auth.device(&token?, now()).ok()??;
    let claimed = Some(authorization.client.device_id)
        .filter(|claimed| !claimed.is_empty())
        .or_else(|| web::query(uri).remove(DEVICE_PARAMETER))
        .filter(|claimed| !claimed.is_empty());
    let bound = match claimed {
        Some(claimed) => web::same_secret(&claimed, &device.device_id),
        None => binding == Binding::Token,
    };
    bound.then_some((user, device))
}

pub async fn enabled() -> Json<bool> {
    Json(true)
}

pub async fn initiate<T: Transport>(State(auth): Shared<T>, headers: HeaderMap) -> Response {
    let client = web::authorization(&headers).client;
    if client.device_id.is_empty() {
        return (StatusCode::BAD_REQUEST, "The DeviceId field is missing.").into_response();
    }
    match auth.initiate(client, now()) {
        Ok(status) => Json(quick_connect_dto(&status)).into_response(),
        Err(error) => failure(&error),
    }
}

pub async fn connect<T: Transport>(State(auth): Shared<T>, uri: Uri) -> Response {
    let secret = web::query(&uri).remove("secret").unwrap_or_default();
    match auth.quick_connect().status(&secret, now()) {
        Some(status) => Json(quick_connect_dto(&status)).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn authorize<T: Transport>(
    State(auth): Shared<T>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some((user, _)) = authenticated(&auth, &headers, &uri, Binding::Device) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let code = web::query(&uri).remove("code").unwrap_or_default();
    match auth.authorize(user.id, &code, now()) {
        Ok(_) => Json(true).into_response(),
        Err(error) => failure(&error),
    }
}

pub async fn authenticate_with_quick_connect<T: Transport>(
    State(auth): Shared<T>,
    LimitedBody(body): LimitedBody<MAX_QUICK_CONNECT_BODY>,
) -> Response {
    let secret = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| {
            ["Secret", "secret"]
                .iter()
                .find_map(|name| value.get(*name)?.as_str().map(str::to_owned))
        })
        .unwrap_or_default();
    let Authenticated { user, token, .. } = match auth.authenticate(&secret, now()).await {
        Ok(authenticated) => authenticated,
        Err(Error::UnknownCode | Error::NotAuthorized) => {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        Err(error) => return failure(&error),
    };
    let Ok(Some((_, device))) = auth.device(token.expose(), now()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    Json(json!({
        "User": user_dto(&user),
        "SessionInfo": session_dto(&user, &device),
        "AccessToken": token.expose(),
        "ServerId": ids::server(),
    }))
    .into_response()
}

pub async fn authenticate_by_name() -> Response {
    let message = format!(
        "This server accepts only Quick Connect. Open {}/web in a browser, choose Quick Connect in \
         the user menu and enter the code.",
        crabby_config::PUBLIC_URL.trim_end_matches('/')
    );
    (StatusCode::UNAUTHORIZED, message).into_response()
}

pub async fn public_users() -> Json<Value> {
    Json(json!([]))
}

pub async fn logout<T: Transport>(
    State(auth): Shared<T>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let (_, token) = web::token(&headers, &uri);
    let mut response = match token {
        None => StatusCode::UNAUTHORIZED.into_response(),
        Some(token) => match auth.logout(&token).await {
            Ok(true) => StatusCode::NO_CONTENT.into_response(),
            Ok(false) => StatusCode::UNAUTHORIZED.into_response(),
            Err(error) => failure(&error),
        },
    };
    if browser::known(&headers) {
        response
            .headers_mut()
            .append(header::SET_COOKIE, browser::logged_out());
    }
    response
}
