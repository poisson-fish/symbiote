//! Single-call inference for private standard streams and the paired proxy.
//! No session state, workspace access or tool dispatch.
use super::{Completion, Control, ModelRequest, Provider, estimate, profile::ChatCompletions};
use crate::protocol::{
    self, MAX_PROMPT, Usage,
    provider::{ErrorCode, Reply, Request},
};
use std::{
    io::{BufRead, Write},
    path::Path,
    sync::atomic::AtomicBool,
    time::Instant,
};

pub fn serve(
    path: &Path,
    name: &str,
    mut input: impl BufRead,
    mut output: impl Write,
) -> anyhow::Result<()> {
    // Neither deserialization errors nor adapter errors are safe wire messages.
    let reply = match protocol::receive(&mut input) {
        Ok(Some(request)) => respond(path, name, request, |text| {
            protocol::send(&mut output, &Reply::Delta { text })
        }),
        _ => Err(ErrorCode::InvalidRequest),
    };
    protocol::send(
        &mut output,
        &reply.unwrap_or_else(|code| Reply::Error { code }),
    )
}

fn respond(
    path: &Path,
    name: &str,
    request: Request,
    emit: impl FnMut(String) -> anyhow::Result<()>,
) -> Result<Reply, ErrorCode> {
    let model = ChatCompletions::shared(path, name).map_err(|_| ErrorCode::ProfileUnavailable)?;
    match request {
        Request::Describe {} => Ok(Reply::Profile {
            profile: model.profile,
        }),
        Request::Prompt { text } => prompt(&model, text, emit),
    }
}

fn prompt(
    provider: &dyn Provider,
    text: String,
    emit: impl FnMut(String) -> anyhow::Result<()>,
) -> Result<Reply, ErrorCode> {
    let limits = provider.limits();
    let cancel = AtomicBool::new(false);
    let control = Control::new(&cancel, limits);
    let request = ModelRequest {
        instruction: "Answer the user's prompt with text only.".into(),
        user: text,
        history: String::new(),
        tools: vec![],
        observations: vec![],
        reply_tokens: limits.reply_tokens,
    };
    let input = validate(provider, &request)?;
    let mut usage = Usage::default();
    infer(provider, &request, input, control, &mut usage, emit)?;
    Ok(Reply::Finished { usage })
}

// Validate the exact serialized body before reserving any provider quota.
pub(crate) fn validate(provider: &dyn Provider, request: &ModelRequest) -> Result<u64, ErrorCode> {
    let limits = provider.limits();
    if !(1..=limits.reply_tokens).contains(&request.reply_tokens)
        || limits
            .steps
            .is_some_and(|cap| request.observations.len() >= cap.get() as usize)
        || request.user.trim().is_empty()
        || request.user.len() > MAX_PROMPT
    {
        return Err(ErrorCode::InvalidRequest);
    }
    let input = estimate(
        provider
            .input_bytes(request)
            .map_err(|_| ErrorCode::InferenceFailed)?,
    );
    let available = limits.available_tokens(0);
    if input + request.reply_tokens > available {
        return Err(ErrorCode::LimitReached);
    }
    Ok(input)
}

pub(crate) fn infer(
    provider: &dyn Provider,
    request: &ModelRequest,
    input: u64,
    control: Control<'_>,
    usage: &mut Usage,
    emit: impl FnMut(String) -> anyhow::Result<()>,
) -> Result<Completion, ErrorCode> {
    let start = Instant::now();
    let mut limits = provider.limits();
    limits.reply_tokens = request.reply_tokens;
    *usage = Usage {
        model_calls: 1,
        estimated_input_tokens: input,
        ..Usage::default()
    };
    let mut completion = Completion::default();
    let result = completion.read(
        provider,
        request,
        control,
        limits.available_bytes(0),
        usage,
        emit,
    );
    usage.estimated_output_tokens = estimate(completion.bytes);
    usage.elapsed_ms = start.elapsed().as_millis() as u64;
    if control.stopped()
        || completion.length
        || completion.cost(input) > limits.available_tokens(0)
        || usage
            .reported_output_tokens
            .is_some_and(|n| n > limits.reply_tokens)
    {
        return Err(ErrorCode::LimitReached);
    }
    result.map_err(|e| {
        if e.is::<super::profile::SignInRequired>() {
            ErrorCode::SignInRequired
        } else {
            ErrorCode::InferenceFailed
        }
    })?;
    Ok(completion)
}
