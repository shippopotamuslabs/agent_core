//! Tool-loop guardrails: max turn count, soft-failure streak, configurable greedy extension.
//!
//! Greedy extension is a **budget mechanism, not a gate bypass**: when the
//! last model response names a tool on the host-declared relevance list
//! ([`ToolGreedyExtensionSemantics`](crate::tool_semantics::ToolGreedyExtensionSemantics),
//! matched by exact [`ToolName`](crate::tool_name::ToolName)), the tool-call
//! cap grows by `extra_turns`. It never makes a tool callable — the
//! discovery gate decides that independently.

use crate::agent_tool_budget::AgentToolBudgetMeta;
use crate::parsed_tool_args::ParsedToolResult;
use crate::session::AgentConfig;
use crate::tool_name::ToolName;
use log::warn;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnBookkeepingResult {
    /// True when parallel soft-failure exhaustion log was emitted (Kotlin: `validation retry exhausted`).
    pub validation_retry_exhaustion_logged: bool,
}

/// Kotlin-compatible soft failure: JSON object with top-level `error` key,
/// `status: "error"`, or `data: null` when no `results` array is present.
///
/// FFI/boundary entry for raw result strings: parses once via
/// [`ParsedToolResult`]. The single implementation is
/// `is_soft_failure_value` in `parsed_tool_args`; hot paths parse once and
/// call [`ParsedToolResult::is_soft_failure`] instead of this entry.
pub fn is_soft_failure_result_json(result_json: &str) -> bool {
    ParsedToolResult::parse(result_json).is_soft_failure()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GuardrailState {
    /// Total tool executions in the current session loop (Kotlin `toolCallCount`).
    pub tool_calls_executed: u32,
    /// Consecutive tool turns where every completed result was soft failure (no hard failure, no non-soft outcome).
    pub consecutive_soft_failure_turns: u32,
    /// Consecutive envelope parse failures (TOOL-PARSE-002).
    pub consecutive_envelope_parse_failures: u32,
    /// Consecutive transient model API transport failures for the in-flight model turn.
    pub consecutive_model_api_failures: u32,
}

impl GuardrailState {
    pub fn effective_max_tool_calls(
        &self,
        config: &AgentConfig,
        last_model_response_tool_names: &[ToolName],
    ) -> u32 {
        let mut cap = config.max_turns;
        for last in last_model_response_tool_names {
            for greedy in &config.tool_semantics.greedy_extension_tools {
                // Both sides are canonical identities: plain equality (m3).
                if greedy.tool_name == *last {
                    cap = cap.max(self.tool_calls_executed.saturating_add(greedy.extra_turns));
                }
            }
        }
        cap
    }

    pub fn allow_tool_call(
        &self,
        config: &AgentConfig,
        last_model_response_tool_names: &[ToolName],
    ) -> bool {
        self.tool_calls_executed
            < self.effective_max_tool_calls(config, last_model_response_tool_names)
            && self.consecutive_soft_failure_turns < config.tool_retry_limit
            && self.consecutive_envelope_parse_failures < config.tool_retry_limit
    }

    pub fn reset_envelope_parse_failures(&mut self) {
        self.consecutive_envelope_parse_failures = 0;
    }

    pub fn record_envelope_parse_failure(&mut self) {
        self.consecutive_envelope_parse_failures =
            self.consecutive_envelope_parse_failures.saturating_add(1);
    }

    pub fn reset_model_api_failures(&mut self) {
        self.consecutive_model_api_failures = 0;
    }

    pub fn record_model_api_failure(&mut self) {
        self.consecutive_model_api_failures = self.consecutive_model_api_failures.saturating_add(1);
    }

    pub fn count_tool_executed(&mut self, n: u32) {
        self.tool_calls_executed = self.tool_calls_executed.saturating_add(n);
    }

    pub fn tool_budget_snapshot(
        &self,
        config: &AgentConfig,
        last_model_response_tool_names: &[ToolName],
    ) -> AgentToolBudgetMeta {
        let limit = self.effective_max_tool_calls(config, last_model_response_tool_names);
        let used = self.tool_calls_executed;
        let allow = self.allow_tool_call(config, last_model_response_tool_names);
        let reason = if allow {
            None
        } else {
            Some(crate::agent_tool_budget::resolve_shutdown_reason(
                self,
                config,
                last_model_response_tool_names,
            ))
        };
        AgentToolBudgetMeta {
            tool_calls_used: used,
            tool_calls_limit: limit,
            tool_calls_remaining: limit.saturating_sub(used),
            allow_tool_call: allow,
            reason,
        }
    }

    pub fn on_tool_turn_finished(
        &mut self,
        config: &AgentConfig,
        parallel_tool_calls: usize,
        turn_had_tool_calls: bool,
        turn_had_hard_failure: bool,
        turn_had_non_soft_outcome: bool,
        log_tag: &str,
    ) -> TurnBookkeepingResult {
        let mut validation_retry_exhaustion_logged = false;
        if turn_had_hard_failure || turn_had_non_soft_outcome {
            self.consecutive_soft_failure_turns = 0;
        } else if turn_had_tool_calls {
            self.consecutive_soft_failure_turns =
                self.consecutive_soft_failure_turns.saturating_add(1);
            if parallel_tool_calls >= 2
                && self.consecutive_soft_failure_turns >= config.tool_retry_limit
            {
                warn!(
                    target: "agent_core",
                    "validation retry exhausted tag={log_tag} (repeated parallel tool calls returned only soft errors)",
                );
                validation_retry_exhaustion_logged = true;
            }
        }
        TurnBookkeepingResult {
            validation_retry_exhaustion_logged,
        }
    }
}

/// Kani proof harnesses for the guardrail invariants (ENC-865).
///
/// Adopt-narrowly decision (ENC-865 spike, Dec 2026): Kani is used in this
/// crate ONLY for integer-shaped invariants like these — pure counter /
/// cap arithmetic where a proof covers the whole u32 state space instead
/// of sampled test points. Run them manually or nightly
/// (`cargo kani --harness <name>`); they are never a PR gate. Do NOT
/// extend Kani to String/serde/regex-shaped code (truncate, envelope
/// parsing, JSON repair, canonicalize): CBMC drowns in symbolic
/// String/Vec allocation modeling there — the spike's truncate harnesses
/// never proved even at a 3-char bound on a 6 GB machine — and
/// fuzzing/proptest buys those bug classes cheaper.
///
/// Related documented behavior, found by the same spike: when the byte
/// budget passed to `truncate_tool_result_json` is smaller than the
/// truncation note itself (42 bytes), the function returns the full note
/// and the output exceeds the budget. That is documented behavior
/// (`out.len() <= max(budget, note_len)`), not a bug fixed here.
///
/// Construction note: these harnesses cannot use `AgentConfig::default()`
/// — a probe harness proved it fails verification on its own, because its
/// `token_correction: HashMap::new()` drags in `RandomState` (getrandom +
/// futex), which Kani cannot model. The workaround used below: the
/// guardrail methods read exactly three fields (`max_turns`,
/// `tool_retry_limit`, `tool_semantics`), so each harness writes only
/// those into uninitialized memory and hands out a reference; the owner
/// is `mem::forget`-ed instead of dropped. Sound for these harnesses
/// because the three written fields are fully initialized and no code
/// under verification reads any other field. The construction is inlined
/// in each harness on purpose: factoring it into a helper that returns
/// the raw pointer across a function boundary loses CBMC's allocation
/// provenance and the proofs fail on pointer safety checks (verified
/// during the ENC-865 landing). The greedy extension list is left empty:
/// that is the default production shape, and the greedy variant is
/// deliberately NOT proved here (same provenance wall when the list is
/// populated through this construction).
#[cfg(kani)]
mod proofs {
    use super::*;

    fn any_state() -> GuardrailState {
        GuardrailState {
            tool_calls_executed: kani::any(),
            consecutive_soft_failure_turns: kani::any(),
            consecutive_envelope_parse_failures: kani::any(),
            consecutive_model_api_failures: kani::any(),
        }
    }

    /// Bounded interleavings: 8 steps of symbolic operations from a fresh
    /// state. A harness-side model tracks the expected counter values with
    /// the documented saturating semantics; after every step the real state
    /// must equal the model exactly (this is what "counters never wrap"
    /// means operationally) and the budget gate must stay consistent.
    #[kani::proof]
    #[kani::unwind(12)]
    fn guardrail_counters_never_wrap_under_interleavings() {
        // No-greedy bypass config (see module comment); names slice is
        // empty throughout, so the effective cap is constantly max_turns.
        let mut semantics = crate::tool_semantics::ToolSemanticsConfig::agnostic();
        semantics.greedy_extension_tools = Vec::new();
        let mut config_owner = std::mem::MaybeUninit::<AgentConfig>::uninit();
        let config_ptr = config_owner.as_mut_ptr();
        unsafe {
            std::ptr::addr_of_mut!((*config_ptr).max_turns).write(kani::any());
            std::ptr::addr_of_mut!((*config_ptr).tool_retry_limit).write(kani::any());
            std::ptr::addr_of_mut!((*config_ptr).tool_semantics).write(semantics);
        }
        let config: &AgentConfig = unsafe { &*config_ptr };
        let names: &[ToolName] = &[];
        let mut state = GuardrailState::default();
        let mut model = GuardrailState::default();

        for _ in 0..8 {
            let op: u8 = kani::any();
            kani::assume(op <= 5);
            match op {
                0 => {
                    let n: u32 = kani::any();
                    state.count_tool_executed(n);
                    model.tool_calls_executed = model.tool_calls_executed.saturating_add(n);
                }
                1 => {
                    state.record_envelope_parse_failure();
                    model.consecutive_envelope_parse_failures =
                        model.consecutive_envelope_parse_failures.saturating_add(1);
                }
                2 => {
                    state.reset_envelope_parse_failures();
                    model.consecutive_envelope_parse_failures = 0;
                }
                3 => {
                    state.record_model_api_failure();
                    model.consecutive_model_api_failures =
                        model.consecutive_model_api_failures.saturating_add(1);
                }
                4 => {
                    state.reset_model_api_failures();
                    model.consecutive_model_api_failures = 0;
                }
                _ => {
                    let had_calls: bool = kani::any();
                    let hard: bool = kani::any();
                    let non_soft: bool = kani::any();
                    let parallel: usize = kani::any();
                    kani::assume(parallel <= 3);
                    state
                        .on_tool_turn_finished(config, parallel, had_calls, hard, non_soft, "kani");
                    if hard || non_soft {
                        model.consecutive_soft_failure_turns = 0;
                    } else if had_calls {
                        model.consecutive_soft_failure_turns =
                            model.consecutive_soft_failure_turns.saturating_add(1);
                    }
                }
            }
            assert_eq!(state.tool_calls_executed, model.tool_calls_executed);
            assert_eq!(
                state.consecutive_envelope_parse_failures,
                model.consecutive_envelope_parse_failures
            );
            assert_eq!(
                state.consecutive_model_api_failures,
                model.consecutive_model_api_failures
            );
            assert_eq!(
                state.consecutive_soft_failure_turns,
                model.consecutive_soft_failure_turns
            );
            // Once the executed count reaches the effective cap, the gate
            // is closed at every point in every interleaving.
            if state.tool_calls_executed >= state.effective_max_tool_calls(config, names) {
                assert!(!state.allow_tool_call(config, names));
            }
        }
        std::mem::forget(config_owner);
    }

    /// Non-greedy-path invariants: empty greedy list, empty name slice —
    /// the default production configuration shape. Proved for EVERY u32
    /// value of all four counters, every `max_turns`, and every
    /// `tool_retry_limit`: the effective cap is exactly `max_turns`; the
    /// budget snapshot is always consistent (`used` echoes the counter,
    /// `limit == max_turns`, `remaining == max_turns.saturating_sub(used)`,
    /// and its allow flag equals `allow_tool_call()`); and each gate,
    /// once tripped, forces `allow == false`.
    #[kani::proof]
    #[kani::unwind(6)]
    fn guardrail_invariants_no_greedy() {
        // Config with ONLY the three read fields written, greedy list
        // left as agnostic()'s empty default.
        let mut semantics = crate::tool_semantics::ToolSemanticsConfig::agnostic();
        semantics.greedy_extension_tools = Vec::new();
        let mut uninit = std::mem::MaybeUninit::<AgentConfig>::uninit();
        let ptr = uninit.as_mut_ptr();
        let max_turns: u32 = kani::any();
        let retry_limit: u32 = kani::any();
        unsafe {
            std::ptr::addr_of_mut!((*ptr).max_turns).write(max_turns);
            std::ptr::addr_of_mut!((*ptr).tool_retry_limit).write(retry_limit);
            std::ptr::addr_of_mut!((*ptr).tool_semantics).write(semantics);
        }
        let config: &AgentConfig = unsafe { &*ptr };

        let state = any_state();
        // With no greedy tools, the cap is exactly max_turns.
        assert_eq!(state.effective_max_tool_calls(config, &[]), max_turns);
        let snapshot = state.tool_budget_snapshot(config, &[]);
        assert_eq!(snapshot.tool_calls_used, state.tool_calls_executed);
        assert_eq!(snapshot.tool_calls_limit, max_turns);
        assert_eq!(
            snapshot.tool_calls_remaining,
            max_turns.saturating_sub(state.tool_calls_executed)
        );
        assert_eq!(snapshot.allow_tool_call, state.allow_tool_call(config, &[]));
        if state.tool_calls_executed >= max_turns {
            assert!(!state.allow_tool_call(config, &[]));
        }
        if state.consecutive_soft_failure_turns >= retry_limit {
            assert!(!state.allow_tool_call(config, &[]));
        }
        if state.consecutive_envelope_parse_failures >= retry_limit {
            assert!(!state.allow_tool_call(config, &[]));
        }
        std::mem::forget(uninit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::AgentConfig;
    use crate::tool_semantics::ToolGreedyExtensionSemantics;

    fn cfg() -> AgentConfig {
        AgentConfig::default()
    }

    fn greedy_cfg() -> AgentConfig {
        let mut config = AgentConfig::default();
        config.tool_semantics.greedy_extension_tools = vec![ToolGreedyExtensionSemantics {
            tool_name: crate::tool_name::ToolName::new("append_blocks").expect("valid name"),
            extra_turns: 20,
        }];
        config
    }

    #[test]
    fn allow_true_under_limit_false_at_limit() {
        let mut g = GuardrailState::default();
        let c = cfg();
        assert!(g.allow_tool_call(&c, &[]));
        g.count_tool_executed(c.max_turns);
        assert!(!g.allow_tool_call(&c, &[]));
    }

    #[test]
    fn three_turn_all_soft_failure_disables_tools() {
        let mut g = GuardrailState::default();
        let c = cfg();
        assert!(g.allow_tool_call(&c, &[]));

        g.count_tool_executed(2);
        g.on_tool_turn_finished(&c, 2, true, false, false, "t");

        g.count_tool_executed(2);
        g.on_tool_turn_finished(&c, 2, true, false, false, "t");

        assert!(g.allow_tool_call(&c, &[]));

        g.count_tool_executed(2);
        let r = g.on_tool_turn_finished(&c, 2, true, false, false, "t");
        assert!(r.validation_retry_exhaustion_logged);
        assert!(!g.allow_tool_call(&c, &[]));
    }

    #[test]
    fn hard_failure_resets_soft_failure_streak() {
        let mut g = GuardrailState::default();
        let c = cfg();

        g.count_tool_executed(1);
        g.on_tool_turn_finished(&c, 1, true, false, false, "t");
        g.count_tool_executed(1);
        g.on_tool_turn_finished(&c, 1, true, false, false, "t");

        g.count_tool_executed(1);
        g.on_tool_turn_finished(&c, 1, true, true, false, "t");

        assert_eq!(g.consecutive_soft_failure_turns, 0);
        assert!(g.allow_tool_call(&c, &[]));
    }

    #[test]
    fn non_soft_result_resets_streak() {
        let mut g = GuardrailState::default();
        let c = cfg();
        g.count_tool_executed(1);
        g.on_tool_turn_finished(&c, 1, true, false, false, "t");
        g.count_tool_executed(1);
        g.on_tool_turn_finished(&c, 1, true, false, true, "t");
        assert_eq!(g.consecutive_soft_failure_turns, 0);
        assert!(g.allow_tool_call(&c, &[]));
    }

    #[test]
    fn greedy_extension_extends_cap() {
        let mut g = GuardrailState::default();
        g.count_tool_executed(15);
        let mut c = greedy_cfg();
        c.max_turns = 20;
        assert!(g.allow_tool_call(&c, &[ToolName::new("append_blocks").expect("valid name")]));
        g.count_tool_executed(5);
        assert!(!g.allow_tool_call(&c, &[]));
        assert!(g.allow_tool_call(&c, &[ToolName::new("append_blocks").expect("valid name")]));
    }

    #[test]
    fn multi_tool_calls_increment_total() {
        let mut g = GuardrailState::default();
        let c = cfg();
        g.count_tool_executed(3);
        assert_eq!(g.tool_calls_executed, 3);
        assert!(g.allow_tool_call(&c, &[]));
    }

    #[test]
    fn recursion_semantics_stop_at_effective_cap() {
        let mut g = GuardrailState::default();
        let c = cfg();
        g.count_tool_executed(c.max_turns);
        assert!(!g.allow_tool_call(&c, &[]));
    }

    #[test]
    fn soft_failure_detection_matches_legacy_kotlin_shapes() {
        assert!(is_soft_failure_result_json(r#"{"error":"x"}"#));
        assert!(is_soft_failure_result_json(r#"{"status":"error"}"#));
        assert!(is_soft_failure_result_json(r#"{"status":"ERROR"}"#));
        assert!(is_soft_failure_result_json(r#"{"data":null}"#));
        assert!(!is_soft_failure_result_json(r#"{"results":[]}"#));
        assert!(!is_soft_failure_result_json(
            r#"{"data":null,"results":[]}"#
        ));
    }

    #[test]
    fn tb_01_tool_budget_snapshot_mid_loop() {
        let g = GuardrailState {
            tool_calls_executed: 17,
            ..GuardrailState::default()
        };
        let c = cfg();
        let snapshot = g.tool_budget_snapshot(&c, &[]);
        assert_eq!(snapshot.tool_calls_used, 17);
        assert_eq!(snapshot.tool_calls_limit, 20);
        assert_eq!(snapshot.tool_calls_remaining, 3);
        assert!(snapshot.allow_tool_call);
        assert!(snapshot.reason.is_none());
    }

    #[test]
    fn tb_03_tool_budget_snapshot_first_tool() {
        let g = GuardrailState {
            tool_calls_executed: 1,
            ..GuardrailState::default()
        };
        let c = cfg();
        let snapshot = g.tool_budget_snapshot(&c, &[]);
        assert_eq!(snapshot.tool_calls_used, 1);
        assert_eq!(snapshot.tool_calls_limit, 20);
        assert_eq!(snapshot.tool_calls_remaining, 19);
        assert!(snapshot.allow_tool_call);
    }

    #[test]
    fn tb_09_tool_budget_snapshot_greedy_extension() {
        let g = GuardrailState {
            tool_calls_executed: 21,
            ..GuardrailState::default()
        };
        let c = greedy_cfg();
        let snapshot =
            g.tool_budget_snapshot(&c, &[ToolName::new("append_blocks").expect("valid name")]);
        assert_eq!(snapshot.tool_calls_limit, 41);
        assert_eq!(snapshot.tool_calls_used, 21);
        assert_eq!(snapshot.tool_calls_remaining, 20);
        assert!(snapshot.allow_tool_call);
    }

    #[test]
    fn envelope_parse_streak_disables_allow_tool_call_at_limit() {
        let mut g = GuardrailState::default();
        let c = cfg();
        assert!(g.allow_tool_call(&c, &[]));
        g.consecutive_envelope_parse_failures = c.tool_retry_limit;
        assert!(!g.allow_tool_call(&c, &[]));
    }
}
