//! Admission is based on rendered input, independently of transport framing.
//! New actions must leave space to report their results.
use super::*;
use std::{
    borrow::Cow,
    sync::{Arc, Mutex},
};

const ANSWER: &str = "\nNo more tools. Answer the user now using only the available evidence. \
    Summarize findings and unfinished work. Do not request or simulate calls, print tool markup \
    or promise further actions.";
const MIN_REPLY: u64 = 128;

// Every active run holds its next inference. Before offering tools, reserve
// another inference for the answer and one dispatch. Thus two completions
// arriving together cannot spend the same allowance. A queued or failed
// admission returns its reservation without charging usage.
struct Pool {
    calls: u32,
    tools: u32,
    returned_tokens: u64,
    child_cost: u64,
}

// A remote turn gets a disjoint part of this pool. Keep zero distinct from
// "unlimited" on the wire, in particular for the last tool in a chain.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Allowance {
    calls: u32,
    tools: u32,
    tokens: u64,
}

impl Allowance {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(self.calls > 0 && self.tokens > 0, "empty allowance");
        Ok(())
    }
}

pub(crate) struct Budget {
    pool: Arc<Mutex<Pool>>,
    calls: u32,
    tool: bool,
    tokens: u64,
    spent: u64,
    pub(crate) deadline: Instant,
    reserve: u64,
    child: bool,
    shares: u32,
}

impl Drop for Budget {
    fn drop(&mut self) {
        let mut pool = self.pool.lock().unwrap();
        pool.calls += self.calls;
        pool.tools += u32::from(self.tool);
        if self.child {
            pool.returned_tokens += self.tokens;
            pool.child_cost = pool.child_cost.saturating_add(self.spent);
        }
    }
}

impl Budget {
    pub(crate) fn new(limits: Limits, tools: u32) -> Self {
        Self {
            pool: Arc::new(Mutex::new(Pool {
                calls: limits.steps.map_or(u32::MAX, |s| s.get()) - 1,
                tools: if tools == 0 { u32::MAX } else { tools },
                returned_tokens: 0,
                child_cost: 0,
            })),
            calls: 1,
            tool: false,
            tokens: limits.run_tokens.unwrap_or(u64::MAX),
            spent: 0,
            deadline: Instant::now() + Duration::from_secs(limits.seconds),
            reserve: 0,
            child: false,
            shares: 1,
        }
    }

    // Assume the full allowance was spent once it leaves the gateway. Only
    // a final, validated receipt from the original stream can return credit.
    pub(crate) fn lend(&mut self) -> Allowance {
        let mut pool = self.pool.lock().unwrap();
        let calls = pool.calls / self.shares;
        let tools = pool.tools / self.shares;
        pool.calls -= calls;
        pool.tools -= tools;
        let grant = Allowance {
            calls: calls + std::mem::take(&mut self.calls),
            tools,
            tokens: std::mem::take(&mut self.tokens),
        };
        self.spent = 0;
        grant
    }

    pub(crate) fn receive(grant: Allowance, limits: Limits, deadline: Instant) -> Self {
        debug_assert!(grant.validate().is_ok());
        let mut budget = Self::new(limits, grant.tools);
        budget.child = true;
        budget.tokens = budget.tokens.min(grant.tokens);
        budget.deadline = budget.deadline.min(deadline);
        {
            let mut pool = budget.pool.lock().unwrap();
            pool.calls = pool.calls.min(grant.calls - 1);
            pool.tools = grant.tools;
        }
        budget
    }

    // Only an isolated destination budget can issue a receipt. A destination
    // provider may have imposed tighter limits since the parent's admission.
    pub(crate) fn unused(&self) -> Allowance {
        let pool = self.pool.lock().unwrap();
        Allowance {
            calls: self.calls + pool.calls,
            tools: u32::from(self.tool) + pool.tools,
            tokens: self.remaining(),
        }
    }

    pub(crate) fn settle(&mut self, grant: Allowance, unused: Allowance) -> Result<()> {
        ensure!(
            unused.calls <= grant.calls
                && unused.tools <= grant.tools
                && unused.tokens <= grant.tokens,
            "invalid receipt"
        );
        let mut pool = self.pool.lock().unwrap();
        pool.calls += unused.calls;
        pool.tools += unused.tools;
        self.tokens = unused.tokens;
        Ok(())
    }

    fn reclaim(&mut self) {
        let mut pool = self.pool.lock().unwrap();
        self.tokens += std::mem::take(&mut pool.returned_tokens);
        self.spent = self
            .spent
            .saturating_add(std::mem::take(&mut pool.child_cost));
    }

    pub(super) fn prepare_step(&mut self) {
        if !self.child {
            self.reclaim();
        }
        let mut pool = self.pool.lock().unwrap();
        if self.calls == 1 && pool.calls > 0 {
            pool.calls -= 1;
            self.calls += 1;
        }
        if !self.tool && self.calls > 1 && pool.tools > 0 {
            pool.tools -= 1;
            self.tool = true;
        }
    }

    pub(super) fn last_call(&self) -> bool {
        self.calls <= 1
    }
    pub(super) fn only_answer_left(&self) -> bool {
        self.last_call() && self.pool.lock().unwrap().calls == 0
    }
    pub(super) fn tools_exhausted(&self) -> bool {
        !self.tool && (!self.last_call() || self.pool.lock().unwrap().tools == 0)
    }
    pub(super) fn remaining(&self) -> u64 {
        self.tokens.saturating_sub(self.spent)
    }
    pub(super) fn charge(&mut self, cost: u64) {
        self.calls -= 1;
        self.spent = self.spent.saturating_add(cost);
    }
    pub(super) fn exceeded(&self) -> bool {
        self.spent > self.tokens
    }
    pub(super) fn dispatch(&mut self, reserve: u64) {
        self.tool = false;
        self.reserve = reserve;
    }

    // A serial child borrows everything except the parent's final answer.
    // Parallel requests need disjoint token windows even before usage arrives.
    // Prefer running inline when the parent cannot afford a wait and an answer.
    pub(crate) fn child(&mut self, parallel_slots: usize) -> Option<(Self, bool)> {
        if self.child {
            return None;
        }
        self.reclaim();
        let time = self.deadline.saturating_duration_since(Instant::now());
        let deadline = self.deadline - (time / 4).min(Duration::from_secs(5));
        let mut pool = self.pool.lock().unwrap();
        let available = self.remaining().saturating_sub(self.reserve);
        if pool.calls == 0 || available == 0 || deadline <= Instant::now() {
            return None;
        }
        pool.calls -= 1;
        let parallel =
            parallel_slots > 0 && pool.calls > 0 && pool.tools > 0 && available > self.reserve;
        let tokens = if parallel {
            // Guarantee the parent a continuation even if its child requests
            // several tools before the parent gets scheduled again.
            pool.calls -= 1;
            pool.tools -= 1;
            self.calls += 1;
            self.tool = true;
            (available / (parallel_slots as u64 + 1))
                .max(self.reserve)
                .min(available / 2)
        } else {
            available
        };
        self.tokens -= tokens;
        Some((
            Self {
                pool: self.pool.clone(),
                calls: 1,
                tool: false,
                tokens,
                spent: 0,
                deadline,
                reserve: 0,
                child: true,
                shares: if parallel {
                    parallel_slots as u32 + 1
                } else {
                    1
                },
            },
            parallel,
        ))
    }
}

// Use the worker's existing partial-preview representation. Keep every
// action, vendor continuation, result type and first row. In particular,
// never turn a match into an empty result or shorten an effect receipt.
fn shorten(result: &mut ToolResult) {
    fn first<T>(rows: &mut Vec<T>, truncated: &mut bool) {
        if rows.len() > 1 {
            rows.truncate(1);
            *truncated = true;
        }
    }
    match result {
        ToolResult::Read {
            lines,
            truncated,
            end,
            next_start,
            ..
        } if lines.len() > 1 => {
            *next_start = Some(lines[1].number);
            *end = Some(lines[0].number);
            first(lines, truncated);
        }
        ToolResult::Grep { hits, truncated } => first(hits, truncated),
        ToolResult::List { entries, truncated } => first(entries, truncated),
        _ => (),
    }
}

// Try the smallest view first, then binary-search for the longest recent
// suffix that fits. Only shorten previous file previews in the model view.
// Keep the latest evidence and the original observations for cycle checks.
fn compact(
    request: &ModelRequest,
    fit: impl Fn(&mut ModelRequest) -> Result<Option<u64>>,
) -> Result<Option<(ModelRequest, u64)>> {
    let mut best = None;
    let mut low = 1;
    let mut high = request.observations.len().saturating_sub(1);
    while low <= high {
        let count = if best.is_none() {
            high
        } else {
            low.midpoint(high)
        };
        let mut view = request.clone();
        for observation in &mut view.observations[..count] {
            shorten(&mut observation.result);
        }
        if let Some(tokens) = fit(&mut view)? {
            best = Some((view, tokens));
            high = count - 1;
        } else {
            low = count + 1;
        }
    }
    Ok(best)
}

// Plan for a tool and its follow-up using a modest reserve. Never divide
// the actual generation allowance in half or carry it across requests.
pub(super) fn input(
    provider: &dyn Provider,
    request: &mut ModelRequest,
    remaining: u64,
) -> Result<Option<u64>> {
    let context = provider.limits().context_tokens;
    let cost = request.fit(provider, context.min(remaining))?;
    if request.tools.is_empty() {
        return Ok(cost);
    }
    let reserve = 1024.min(context / 4);
    Ok(cost.filter(|&tokens| tokens + reserve <= context.min(remaining / 2)))
}

pub(super) struct Step<'a> {
    pub request: Cow<'a, ModelRequest>,
    pub input: u64,
    pub closing: Option<&'static str>,
}

// The run budget covers both the tool request and its follow-up. Context
// and transport limits apply to each request separately.
pub(super) fn next<'a>(
    provider: &dyn Provider,
    request: &'a mut ModelRequest,
    remaining: u64,
    mut closing: Option<&'static str>,
    compact_history: impl FnOnce() -> Option<String>,
    finish_prompt: impl FnOnce(&mut String),
) -> Result<Option<Step<'a>>> {
    let context = provider.limits().context_tokens;
    let available = context.min(remaining);
    let mut cost = input(provider, request, remaining)?;
    if cost.is_none()
        && !request.history.is_empty()
        && let Some(history) = compact_history()
    {
        request.history = history;
        cost = input(provider, request, remaining)?;
    }
    if !request.tools.is_empty() && closing.is_none() && cost.is_none() {
        if let Some((shorter, input)) = compact(request, |view| input(provider, view, remaining))? {
            return Ok(Some(Step {
                request: Cow::Owned(shorter),
                input,
                closing: None,
            }));
        }
        closing = Some(if !provider.fits_transport(request) {
            "The provider request reached the transport size limit."
        } else if remaining / 2 < context {
            "Run token budget too low for another tool and an answer."
        } else {
            "Context window too small for another tool request."
        });
    }
    if closing.is_some() && !request.tools.is_empty() {
        finish_prompt(&mut request.instruction);
        cost = answer(provider, request, available)?;
    }
    Ok(cost.map(|input| Step {
        request: Cow::Borrowed(request),
        input,
        closing,
    }))
}

// A completed, entirely hidden final reply can be replaced once with a
// standalone text report. No tool schemas, tool turns, private continuation
// or failed response text are part of this request.
pub(super) fn report(
    provider: &dyn Provider,
    previous: &ModelRequest,
    available: u64,
) -> Result<Option<ModelRequest>> {
    if !previous.tools.is_empty() || previous.observations.is_empty() {
        return Ok(None);
    }
    let prepare = |request: &mut ModelRequest| {
        profile::text_evidence(request)?;
        request.instruction.push_str(" Write a plain-language report from the recorded results. If the evidence is incomplete, explain what is still unknown.");
        fit_reply(provider, request, available)
    };
    let mut request = previous.clone();
    if prepare(&mut request)?.is_some() {
        return Ok(Some(request));
    }
    Ok(compact(previous, prepare)?.map(|(report, _)| report))
}

// If there is too little room for a report, compact older evidence first.
pub(super) fn answer(
    provider: &dyn Provider,
    request: &mut ModelRequest,
    available: u64,
) -> Result<Option<u64>> {
    let mut final_request = request.clone();
    let cost = fit_answer(provider, &mut final_request, available)?;
    if cost.is_none()
        && let Some((shorter, tokens)) =
            compact(request, |view| fit_answer(provider, view, available))?
    {
        *request = shorter;
        return Ok(Some(tokens));
    }
    if cost.is_none() && request.observations.len() > 1 && provider.can_trim_observations() {
        // Drop only complete, older file-read pairs from this model view.
        // Keep the latest evidence, all effects, and any source of a handle.
        let latest = request.observations.pop().unwrap();
        let mut omitted = 0;
        request.observations.retain(|o| {
            if matches!(
                o.action,
                Tool::List { .. } | Tool::Read { .. } | Tool::Grep { .. } | Tool::Search { .. }
            ) {
                omitted += 1;
                return false;
            }
            true
        });
        request.observations.push(latest);
        if omitted > 0 {
            request
                .history
                .push_str(&format!("\n{omitted} older file results omitted."));
            return fit_answer(provider, request, available);
        }
    }
    *request = final_request;
    Ok(cost)
}

fn fit_answer(
    provider: &dyn Provider,
    request: &mut ModelRequest,
    available: u64,
) -> Result<Option<u64>> {
    provider.prepare_answer(request)?;
    request.tools.clear();
    request.instruction.push_str(ANSWER);
    fit_reply(provider, request, available)
}

fn fit_reply(
    provider: &dyn Provider,
    request: &mut ModelRequest,
    available: u64,
) -> Result<Option<u64>> {
    let cost = request.fit(provider, available)?;
    Ok(cost.filter(|_| request.reply_tokens >= MIN_REPLY.min(available / 4)))
}

// Guard against a model consuming more of the remaining budget than expected
// before requesting a consequential action. Size the exact proposed arguments
// and a worst-case escaped result. This projection is never sent or journaled.
pub(super) fn report_reserve(
    provider: &dyn Provider,
    request: &ModelRequest,
    action: &Tool,
    available: u64,
) -> Result<Option<u64>> {
    let mut projected = request.clone();
    let result = match action {
        Tool::Create { .. } | Tool::EditLines { .. } | Tool::Patch { .. } => ToolResult::Applied,
        Tool::EditPrompt { .. } => ToolResult::PromptEdit { pending: false },
        // Reads have no side effects. Forecast the envelope itself and
        // measure the actual preview on return, even on small local models.
        _ if action.effect() == Effect::Read => ToolResult::Denied,
        _ => {
            // Tool content is JSON inside a message string. Each serialized
            // byte can be escaped once more. Include this in both limits.
            projected.history.push_str(&" ".repeat(2 * MAX_PREVIEW));
            ToolResult::Denied
        }
    };
    projected.observations.push(Observation {
        action: action.clone(),
        result,
    });
    Ok(answer(provider, &mut projected, available)?.map(|input| input + MIN_REPLY))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SourceLine;
    use serde_json::json;

    fn delegated() -> Budget {
        let mut parent = Budget::new(
            Limits {
                run_tokens: Some(8_000),
                steps: std::num::NonZeroU32::new(8),
                ..Default::default()
            },
            5,
        );
        parent.prepare_step();
        parent.charge(500);
        parent.dispatch(1_500);
        parent
    }

    #[test]
    fn remote_allowance_is_disjoint_and_only_confirmed_credit_returns() -> Result<()> {
        let mut parent = delegated();
        let (mut child, parallel) = parent.child(0).unwrap();
        assert!(!parallel);
        let grant = child.lend();
        assert_eq!(
            grant,
            Allowance {
                calls: 6,
                tools: 4,
                tokens: 6_000
            }
        );
        assert_eq!(parent.remaining(), 1_500);
        assert!(parent.only_answer_left());
        let mut destination = Budget::receive(grant, Limits::default(), child.deadline);
        assert!(destination.child(1).is_none());
        destination.prepare_step();
        destination.charge(640);
        destination.dispatch(200);
        destination.prepare_step();
        destination.charge(360);
        let unused = destination.unused();
        assert_eq!(
            unused,
            Allowance {
                calls: 4,
                tools: 3,
                tokens: 5_000
            }
        );
        for forged in [
            Allowance { calls: 7, ..unused },
            Allowance { tools: 5, ..unused },
            Allowance {
                tokens: 6_001,
                ..unused
            },
        ] {
            assert!(child.settle(grant, forged).is_err());
        }
        child.settle(grant, unused)?;
        drop(child);
        parent.reclaim();
        assert_eq!(
            parent.unused(),
            Allowance {
                calls: 5,
                tools: 3,
                tokens: 6_500
            }
        );
        Ok(())
    }

    #[test]
    fn disconnected_turn_never_returns_unconfirmed_budget_or_spends_the_answer() {
        for slots in [0, 2] {
            let mut parent = delegated();
            let (mut child, parallel) = parent.child(slots).unwrap();
            let grant = child.lend();
            drop(child);
            parent.reclaim();
            let current = parent.unused();
            assert_eq!(current.calls + grant.calls, 7);
            assert_eq!(current.tools + grant.tools, 4);
            assert_eq!(current.tokens + grant.tokens, 7_500);
            assert!(current.calls >= 1 && current.tokens >= 1_500);
            if parallel {
                assert!(current.tools >= 1 && current.calls >= 2);
            } else {
                assert!(parent.only_answer_left());
            }
        }
    }

    #[test]
    fn zero_transferred_tools_never_means_unlimited() {
        let grant = Allowance {
            calls: 4,
            tools: 0,
            tokens: 1500,
        };
        assert!(Allowance { calls: 0, ..grant }.validate().is_err());
        assert!(Allowance { tokens: 0, ..grant }.validate().is_err());
        let mut destination = Budget::receive(grant, Limits::default(), Instant::now());
        destination.prepare_step();
        assert!(destination.tools_exhausted());
        assert_eq!(destination.unused(), grant);
    }

    fn example() -> Result<ModelRequest> {
        Ok(serde_json::from_value(json!({
            "instruction":"Help", "user":"Inspect", "tools":["read","patch"],
            "observations":[], "reply_tokens":512
        }))?)
    }

    #[test]
    fn reply_fills_each_rendered_window_without_crossing_decimal_boundaries() -> Result<()> {
        let model = Mock::default();
        let mut request = example()?;
        for available in [30, 48, 129, 134, 1024, 1033, 4096, 10000, 65536, 1_000_000] {
            for len in 0..8 {
                request.user = "x".repeat(len);
                let cost = request.fit(&model, available)?;
                let input = estimate(model.input_bytes(&request)?);
                if input >= available {
                    assert_eq!(cost, None);
                    continue;
                }
                assert_eq!(cost, Some(input));
                assert!(request.reply_tokens > 0 && input + request.reply_tokens <= available);
                request.reply_tokens += 1;
                assert!(estimate(model.input_bytes(&request)?) + request.reply_tokens > available);
            }
        }
        Ok(())
    }

    fn read(number: u32, text: &str) -> Observation {
        Observation {
            action: Tool::Read {
                path: "file".into(),
                start: number,
                count: 1,
            },
            result: ToolResult::Read {
                revision: None,
                start: None,
                end: None,
                next_start: None,
                lines: vec![SourceLine {
                    number,
                    text: text.to_owned(),
                }],
                truncated: false,
            },
        }
    }

    #[test]
    fn frame_pressure_shortens_only_the_oldest_needed_preview() -> Result<()> {
        struct Framed(usize);
        impl Provider for Framed {
            fn fits_transport(&self, request: &ModelRequest) -> bool {
                serde_json::to_vec(request).unwrap().len() <= self.0
            }
            fn can_trim_observations(&self) -> bool {
                false // All call/result pairs must survive.
            }
            fn stream(&self, _: &ModelRequest) -> Result<Stream> {
                panic!("sizing must not call the provider")
            }
        }
        let mut request = example()?;
        request.tools.push("list".into());
        let list = |name: &str| Observation {
            action: Tool::List { path: name.into() },
            result: ToolResult::List {
                entries: vec!["first".into(), "second".into()],
                truncated: false,
            },
        };
        request.observations = vec![list("a"), list("b"), list("c")];
        let original = serde_json::to_vec(&request)?;
        let frame = Framed(original.len() - 1);
        let step = next(&frame, &mut request, 16384, None, || None, |_| panic!())?.unwrap();
        assert!(step.closing.is_none());
        assert!(frame.fits_transport(&step.request));
        assert_eq!(step.request.observations.len(), 3);
        assert!(matches!(&step.request.observations[0].result,
            ToolResult::List {entries, truncated:true} if entries == &["first"]));
        assert_eq!(step.request.observations[1].result, list("b").result);
        assert_eq!(step.request.observations[2].result, list("c").result);
        assert_eq!(request.observations[0].result, list("a").result);
        Ok(())
    }

    #[test]
    fn a_tight_answer_keeps_the_latest_read_and_consequential_receipts() -> Result<()> {
        let model = Mock::default();
        let mut request = example()?;
        let patch = Tool::Patch {
            path: "file".into(),
            before: "old".into(),
            after: "new".into(),
        };
        assert!(report_reserve(&model, &request, &patch, 1)?.is_none());
        assert!(report_reserve(&model, &request, &patch, 1024)?.is_some());
        request.observations = vec![
            read(1, &"x".repeat(1800)),
            Observation {
                action: patch,
                result: ToolResult::Applied,
            },
            read(2, "verified"),
        ];
        let input = answer(&model, &mut request, 400)?.unwrap();
        assert!(request.tools.is_empty());
        assert!(request.history.contains("1 older file results omitted"));
        assert_eq!(request.observations.len(), 2);
        assert_eq!(request.observations[0].result, ToolResult::Applied);
        assert_eq!(request.observations[1].result, read(2, "verified").result);
        assert!(input + request.reply_tokens <= 400 && request.reply_tokens >= MIN_REPLY);
        Ok(())
    }

    #[test]
    fn one_remaining_inference_cannot_dispatch_a_new_action() -> Result<()> {
        struct Last(Limits);
        impl Provider for Last {
            fn tools(&self, worker: &dyn Tools) -> Vec<&'static str> {
                Mock::default().tools(worker)
            }
            fn limits(&self) -> Limits {
                self.0
            }
            fn stream(&self, request: &ModelRequest) -> Result<Stream> {
                assert!(request.tools.is_empty());
                assert!(request.instruction.ends_with(ANSWER));
                let raw = r#"{"tool":"read","path":"x","start":1,"count":1}"#;
                Ok(Box::new(
                    [Ok(Chunk::ToolJson(raw.into())), Ok(Chunk::Stop)].into_iter(),
                ))
            }
        }
        struct Never;
        impl Tools for Never {
            fn execute(&self, _: &ToolRequest) -> ToolResult {
                panic!("final step executed a tool")
            }
        }
        for limits in [
            Limits {
                steps: std::num::NonZeroU32::new(1),
                ..Limits::default()
            },
            Limits {
                run_tokens: Some(1500),
                ..Limits::default()
            },
        ] {
            let (reason, usage) = run(
                "Help".into(),
                &Last(limits),
                &Never,
                &AtomicBool::new(false),
                |e| {
                    assert!(matches!(e, EventKind::Notice { .. }));
                    Ok(())
                },
            )?;
            assert_eq!(reason, Finish::Paused);
            assert_eq!(usage.model_calls, 1);
        }
        Ok(())
    }
}
