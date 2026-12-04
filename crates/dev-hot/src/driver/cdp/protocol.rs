//! The typed shape of CDP messages: the commands a session sends and the frames it reads back.
//! Chrome sends more than is read here, so unknown fields are ignored.

mod commands;
mod replies;

pub use self::commands::{
    encode_command, CallArgument, CallFunctionParams, CompileScriptParams, EvaluateParams,
    EventListenersParams, Method, NavigateParams, NoParams, ObjectGroupParams, QueryObjectsParams,
    ScriptSourceParams,
};
pub use self::replies::{
    relayed_world_name, AuxData, CompiledScript, ContextCreated, CreatedTarget, EventListener,
    EventListeners, ExceptionDetails, ExecutionContext, Frame, FrameTree, FrameTreeResult,
    Incoming, LexicalScopeNames, ObjectReply, QueriedObjects, RemoteObject, ScriptParsed,
    ScriptSource, TargetInfo, TargetInfos, CONTEXT_CREATED_EVENT, RELAYED_WORLD_PREFIX,
    SCRIPT_PARSED_EVENT,
};
