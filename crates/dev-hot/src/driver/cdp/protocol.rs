//! The typed shape of CDP messages: the commands a session sends and the frames it reads back.
//! Chrome sends more than is read here, so unknown fields are ignored.

mod commands;
mod replies;

pub use self::commands::{
    encode_command, CallArgument, CallFunctionParams, EvaluateParams, EventListenersParams, Method,
    NavigateParams, NoParams, ObjectGroupParams, QueryObjectsParams, ScriptSourceParams,
};
pub use self::replies::{
    relayed_world_name, AuxData, ContextCreated, EventListener, EventListeners, ExecutionContext,
    Frame, FrameTree, FrameTreeResult, Incoming, QueriedObjects, RemoteObject, ScriptParsed,
    ScriptSource, CONTEXT_CREATED_EVENT, RELAYED_WORLD_PREFIX, SCRIPT_PARSED_EVENT,
};
