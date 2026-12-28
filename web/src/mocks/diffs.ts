export type DiffLineKind = "context" | "add" | "del"

export type DiffLine = {
  kind: DiffLineKind
  old?: number
  new?: number
  text: string
}

export type DiffHunk = {
  header: string
  lines: DiffLine[]
}

export type ChangedFile = {
  id: string
  path: string
  status: "M" | "A" | "D"
  language: string
  added: number
  deleted: number
  hunks: DiffHunk[]
}

export const changedFiles: ChangedFile[] = [
  {
    id: "provider",
    path: "src/provider.rs",
    status: "M",
    language: "rust",
    added: 22,
    deleted: 6,
    hunks: [
      {
        header: "@@ -108,9 +108,10 @@ impl Provider {",
        lines: [
          { kind: "context", old: 108, new: 108, text: "    pub fn from_env(manifest: &Manifest) -> Result<Provider, String> {" },
          { kind: "context", old: 109, new: 109, text: "        let timeout_secs = provider_timeout(manifest);" },
          { kind: "del", old: 110, text: "        let client = ureq::AgentBuilder::new()" },
          { kind: "del", old: 111, text: "            .timeout(Duration::from_secs(timeout_secs))" },
          { kind: "del", old: 112, text: "            .build();" },
          { kind: "add", new: 110, text: "        let client = ureq::AgentBuilder::new()" },
          { kind: "add", new: 111, text: "            .timeout(Duration::from_secs(timeout_secs))" },
          { kind: "add", new: 112, text: "            .timeout_connect(Duration::from_secs(10))" },
          { kind: "add", new: 113, text: "            .build();" },
          { kind: "context", old: 113, new: 114, text: "        Ok(Provider { client, session_header })" },
          { kind: "context", old: 114, new: 115, text: "    }" },
        ],
      },
      {
        header: "@@ -156,18 +157,30 @@ fn send_with_retry(&self, request: &Request) -> Outcome {",
        lines: [
          { kind: "context", old: 156, new: 157, text: "    let stream = self.stream_enabled;" },
          { kind: "context", old: 157, new: 158, text: "    let mut last_error: Option<ProviderError> = None;" },
          { kind: "del", old: 158, text: "    let attempts = 3;" },
          { kind: "del", old: 159, text: "    for attempt in 0..attempts {" },
          { kind: "del", old: 160, text: "        match self.send_once(request) {" },
          { kind: "add", new: 159, text: "    // A timeout is the absence of an answer, not a server failure: one retry." },
          { kind: "add", new: 160, text: "    let attempts = if last_error.as_ref().is_some_and(ProviderError::is_timeout) {" },
          { kind: "add", new: 161, text: "        2" },
          { kind: "add", new: 162, text: "    } else {" },
          { kind: "add", new: 163, text: "        3" },
          { kind: "add", new: 164, text: "    };" },
          { kind: "add", new: 165, text: "    for attempt in 0..attempts {" },
          { kind: "add", new: 166, text: "        match self.send_once(request) {" },
          { kind: "context", old: 161, new: 167, text: "            Ok(outcome) => return Ok(outcome)," },
          { kind: "context", old: 162, new: 168, text: "            Err(error) if error.is_timeout() => {" },
          { kind: "context", old: 163, new: 169, text: "                note(\"timeout: one repeated attempt\");" },
          { kind: "context", old: 164, new: 170, text: "                last_error = Some(error);" },
          { kind: "context", old: 165, new: 171, text: "            }" },
          { kind: "context", old: 166, new: 172, text: "            Err(error) => {" },
          { kind: "context", old: 167, new: 173, text: "                last_error = Some(error);" },
          { kind: "context", old: 168, new: 174, text: "                pause(backoff(attempt));" },
          { kind: "add", new: 175, text: "                note(\"request failed: retrying\");" },
          { kind: "context", old: 169, new: 176, text: "            }" },
          { kind: "context", old: 170, new: 177, text: "        }" },
          { kind: "context", old: 171, new: 178, text: "    }" },
          { kind: "add", new: 179, text: "    Err(last_error.unwrap_or(ProviderError::NoAnswer))" },
          { kind: "context", old: 172, new: 180, text: "}" },
        ],
      },
      {
        header: "@@ -231,6 +244,13 @@ fn backoff(attempt: u8) -> Duration {",
        lines: [
          { kind: "context", old: 231, new: 244, text: "fn backoff(attempt: u8) -> Duration {" },
          { kind: "context", old: 232, new: 245, text: "    Duration::from_millis(250 * u64::from(attempt + 1))" },
          { kind: "context", old: 233, new: 246, text: "}" },
          { kind: "add", new: 247, text: "" },
          { kind: "add", new: 248, text: "#[cfg(test)]" },
          { kind: "add", new: 249, text: "mod attempts {" },
          { kind: "add", new: 250, text: "    #[test]" },
          { kind: "add", new: 251, text: "    fn a_timeout_has_two_attempts() {" },
          { kind: "add", new: 252, text: "        assert_eq!(attempts_for(true), 2);" },
          { kind: "add", new: 253, text: "    }" },
          { kind: "add", new: 254, text: "}" },
        ],
      },
    ],
  },
  {
    id: "agent",
    path: "src/agent.rs",
    status: "M",
    language: "rust",
    added: 3,
    deleted: 1,
    hunks: [
      {
        header: "@@ -447,10 +447,17 @@ impl Agent {",
        lines: [
          { kind: "context", old: 447, new: 447, text: "            if self.cancelled() {" },
          { kind: "context", old: 448, new: 448, text: "                outcome.interrupted = true;" },
          { kind: "context", old: 449, new: 449, text: "                break;" },
          { kind: "context", old: 450, new: 450, text: "            }" },
          { kind: "del", old: 451, text: "            let output = self.tools.run(step, &ctx);" },
          { kind: "add", new: 451, text: "            // The cancel flag is checked inside the wait as well: a tool that waits" },
          { kind: "add", new: 452, text: "            // for a human must not hold the whole turn until its own timeout." },
          { kind: "add", new: 453, text: "            let output = self.tools.run(step, &ctx, &|| self.cancelled());" },
          { kind: "context", old: 452, new: 454, text: "            if self.cancelled() {" },
          { kind: "context", old: 453, new: 455, text: "                outcome.interrupted = true;" },
          { kind: "context", old: 454, new: 456, text: "                break;" },
          { kind: "context", old: 455, new: 457, text: "            }" },
        ],
      },
    ],
  },
  {
    id: "routing",
    path: "tests/routing.rs",
    status: "M",
    language: "rust",
    added: 31,
    deleted: 0,
    hunks: [
      {
        header: "@@ -312,6 +312,40 @@ fn a_timeout_is_retried_once() {",
        lines: [
          { kind: "context", old: 312, new: 312, text: "    assert_eq!(calls.load(Ordering::SeqCst), 2);" },
          { kind: "context", old: 313, new: 313, text: "}" },
          { kind: "add", new: 314, text: "" },
          { kind: "add", new: 315, text: "#[test]" },
          { kind: "add", new: 316, text: "fn a_server_error_keeps_three_attempts() {" },
          { kind: "add", new: 317, text: "    let calls = Arc::new(AtomicUsize::new(0));" },
          { kind: "add", new: 318, text: "    let server = mock_provider(500, { let calls = calls.clone(); move || {" },
          { kind: "add", new: 319, text: "        calls.fetch_add(1, Ordering::SeqCst);" },
          { kind: "add", new: 320, text: "    }});" },
          { kind: "add", new: 321, text: "    let result = server.send(\"hello\");" },
          { kind: "add", new: 322, text: "" },
          { kind: "add", new: 323, text: "    assert!(result.is_err());" },
          { kind: "add", new: 324, text: "    assert_eq!(calls.load(Ordering::SeqCst), 3);" },
          { kind: "add", new: 325, text: "}" },
          { kind: "add", new: 326, text: "" },
          { kind: "add", new: 327, text: "#[test]" },
          { kind: "add", new: 328, text: "fn an_interrupted_turn_does_not_wait_for_the_tool_timeout() {" },
          { kind: "add", new: 329, text: "    let cancel = Arc::new(AtomicBool::new(false));" },
          { kind: "add", new: 330, text: "    let flag = cancel.clone();" },
          { kind: "add", new: 331, text: "    let tool = WaitingTool::new(Duration::from_secs(120));" },
          { kind: "add", new: 332, text: "    let outcome = run_turn(tool, &|| flag.load(Ordering::SeqCst));" },
          { kind: "add", new: 333, text: "" },
          { kind: "add", new: 334, text: "    assert!(outcome.interrupted);" },
          { kind: "add", new: 335, text: "    assert!(outcome.elapsed < Duration::from_secs(5));" },
          { kind: "add", new: 336, text: "}" },
          { kind: "add", new: 337, text: "" },
          { kind: "add", new: 338, text: "#[test]" },
          { kind: "add", new: 339, text: "fn a_stream_failure_falls_back_to_a_plain_request() {" },
          { kind: "add", new: 340, text: "    let server = mock_stream_without_body();" },
          { kind: "add", new: 341, text: "    let outcome = server.send(\"hello\");" },
          { kind: "add", new: 342, text: "" },
          { kind: "add", new: 343, text: "    assert!(outcome.plain_request_was_used);" },
          { kind: "add", new: 344, text: "}" },
        ],
      },
    ],
  },
]

export const diffSummary = {
  run: "runs/2026-11-06T14-18-32",
  branch: "agent/webui-d1-db5e1fface28",
  files: changedFiles.length,
  added: changedFiles.reduce((total, file) => total + file.added, 0),
  deleted: changedFiles.reduce((total, file) => total + file.deleted, 0),
  checks: [
    { label: "TypeScript typecheck", status: "pass", detail: "tsc --noEmit" },
    { label: "Frontend build", status: "pass", detail: "vite build" },
    { label: "Rust fmt / clippy", status: "pass", detail: "cargo fmt --check" },
    { label: "Rust tests", status: "pass", detail: "209 / 209" },
  ],
  note:
    "Изменения сгенерированы агентом в демо-прогоне. Кнопки приёма и отклонения — демонстрационные.",
}
