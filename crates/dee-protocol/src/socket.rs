use crate::schema::Map;
use serde_json::{Number, Value};

contracts! {
    @conversations::{ConversationView};

    enum ApiRequestType { Request = "request" }

    enum ApiRequestMethod { Get = "GET", Post = "POST" }

    pub struct ApiRequest {
        r#type: ApiRequestType,
        id: String,
        method: ApiRequestMethod,
        path: String,
        body?: Map<Value>,
    }

    enum ApiResponseType { Response = "response" }

    pub struct ApiResponse {
        r#type: ApiResponseType,
        id: String,
        status: Number,
        data?: Value,
        error?: String,
    }

    enum EventType { Event = "event" }

    enum ViewEventName { View = "view" }

    struct ViewEvent {
        r#type: EventType,
        event: ViewEventName,
        data: ConversationView,
    }

    enum PeerTasksEventName { PeerTasks = "peer-tasks" }

    struct PeerTasksEventData {
        device_id: String,
    }

    struct PeerTasksEvent {
        r#type: EventType,
        event: PeerTasksEventName,
        data: PeerTasksEventData,
    }

    pub union ApiEvent { View(Box<ViewEvent>), PeerTasks(PeerTasksEvent) }

    pub union ServerMessage { Response(ApiResponse), Event(ApiEvent) }
}
