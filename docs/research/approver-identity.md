# Research: can an adapter require that the turn's user is the approver

Checked on 2026-12-14. The note answers the question in [issue #398](https://github.com/workandthrive-ai/gnomon-ai/issues/398), which [ADR-0038](../adr/0038-the-model-changes-and-forgets-memory-only-with-a-persons-approval.md) left open. It decides nothing about the design.

In this note, the turn's user is the person whose message started the turn that asked for the approval. The approver is the person who answered.

## Short answer

Every LangChain result below that involves a second user needs that user to have write access to the thread. If the application keeps each thread private to one user, with owner handlers on Agent Server, nobody else can approve, resume or swap a call. A client acting for the thread's own user can still skip the default pause.

- **eve: yes, and it is the default.** Since eve 0.72.0, only the person whose turn requested a call can approve or deny it. The approved call runs as that person, not as whoever answered. An adapter can also make the rule explicit and check the approver inside the tool. Two things get around it: the `once()` helper, and a turn started by an anonymous caller.
- **LangChain, LangGraph and Deep Agents: not built in.** A resume value carries no identity, and no `interrupt_on` option restricts who answers. The resumed run sees whoever resumed it. An adapter can compare that caller with one it recorded at the start of the turn, but where it puts the check and the pause matters. Under the default `interrupt_on` setup a client can skip the pause, and a second user's approval can be applied under the turn user's name.
- **On LangGraph an approval is not bound to what the person was shown.** A caller who can write to a thread can replace the pending tool call. When the turn's user then approves, the replacement runs under their own claims. This happened in both `interrupt_on` modes, and with Agent Server's default authorization a second user can do it. An adapter can stop it by pausing itself and requiring the approval to carry a digest of what was shown.

## What I read and ran

| Item | Version | How |
| --- | --- | --- |
| `eve` | 1.14.0, tag `eve@1.14.0` (commit `2d359967`) | Read the source and docs. Ran it with `eve dev`, `mockModel` from `eve/evals`, a memory provider whose tools need approval, and a custom route auth with two users. |
| `langchain` | 1.7.0 | Read the source. Ran `create_agent` with a scripted model. |
| `deepagents` | 0.7.53 | Read the source. Ran `create_deep_agent`. |
| `langgraph` | 1.3.3 | Read the source. Ran it through the two above. |
| `langgraph-api` | 0.20.3 (Agent Server, PyPI wheel) | Read the source. Ran `langgraph dev` with a custom auth module and two users. |

No run called a model API. "Observed" marks a result from a run. The scripts stayed outside the repository.

## eve

### Who can answer

eve has a request policy (does this call need a person) and an optional response policy (may this person answer). The docs say: "By default, only the person whose turn requested a call can approve or cancel it" ([authorizing approval responses](https://github.com/vercel/eve/blob/2d359967/docs/_parts/human-in-the-loop/authorizing-responses.md)). With no response policy, eve compares the responder's `authenticator`, `issuer`, `principalType` and `principalId` with the requester's and refuses a mismatch ([`responders.ts` L86-L98](https://github.com/vercel/eve/blob/2d359967/packages/eve/src/harness/hitl/responders.ts#L86), [`requester-only.ts`](https://github.com/vercel/eve/blob/2d359967/packages/eve/src/approval/requester-only.ts)). The default arrived in 0.72.0, published 2026-10-07 ([changelog](https://github.com/vercel/eve/blob/2d359967/packages/eve/CHANGELOG.md), `9d42f05`).

A response policy replaces the default. It receives `request.principal` (the requester, fixed when the approval opens) and `response.principal` (the responder).

A channel sets who the responder is. On the eve HTTP channel it is the caller that route auth verified. On Slack it is the person who clicked, unless the application's `onAnswers` says otherwise ([Slack access](https://github.com/vercel/eve/blob/2d359967/docs/channels/slack/_parts/reference/auth-and-access.mdx)). The eve HTTP channel also serves a session only to its members, so by default a second user cannot reach the approval at all ([session access](https://github.com/vercel/eve/blob/2d359967/docs/channels/eve.mdx)).

Observed, with `sessionAccess` set to admit everyone, as a shared space would:

| Case | Result |
| --- | --- |
| Alice's turn asks. Bob presses approve. | Refused: "Only the person who requested this action can respond to this approval." The request stays open. |
| Bob types `approve` as a message. | Nothing is settled. eve holds his message until the turn ends. |
| Alice approves. | The call runs. |
| Response policy that allows anyone. Bob approves. | The call runs with `session.auth.current` = Alice and `ctx.approval.responder` = Bob. |
| Subagent tool that needs approval. Bob answers through the parent session. | Refused by the default. A response policy in the subagent saw Alice as requester and Bob as responder. |
| `once()`. Alice approves, then Bob's turn calls the same tool in the same session. | Bob's call runs with no prompt. |
| Turn started by an anonymous caller. Bob approves. | The call runs. |
| Anonymous caller, response policy that requires `request.principal` to be set. | Refused. |
| Default `sessionAccess`, Bob answers Alice's session. | HTTP 409 `session_not_active`. |

### Identity of the resumed run

The approved call runs as the requester. The docs say "Approval is consent only" and that the call, its recheck and the rest of the turn use the requesting user's identity, "never the approver's" ([human-in-the-loop](https://github.com/vercel/eve/blob/2d359967/docs/human-in-the-loop.md)). This holds since 0.78.0 (`9559de8`). So claims that an adapter builds from `session.auth.current` stay the turn user's claims ([ADR-0039](../adr/0039-adapters-build-a-callers-claims-from-the-frameworks-verified-caller.md)).

An adapter can read the approver as `ctx.approval.responder`, in a `defineTool` tool, which memory provider tools are. Observed: it was set when the tool had a response policy, and absent under the default check even though a person had approved. eve records the responder only on the response policy path.

### What an eve adapter has to do

```ts
approval: {
  request: always(),
  response: ({ request, response }) =>
    request.principal !== null && samePrincipal(response.principal, request.principal)
      ? { status: "allowed" }
      : { status: "rejected", reason: "Only the person who asked can respond." },
},
async execute(input, ctx) {
  // Refuse unless ctx.approval?.responder is the same principal as ctx.session.auth.current.
}
```

- Use `always()`, never `once()`. `once()` remembers by tool name for the whole session, whoever asks next ([`evaluation.ts` L47](https://github.com/vercel/eve/blob/2d359967/packages/eve/src/approval/evaluation.ts#L47)). The docs warn that a remembered approval "is consent, not authorization".
- Require `request.principal`. It is `null` for an anonymous caller, and the default then lets anyone answer ([`intake.ts` L570-L573](https://github.com/vercel/eve/blob/2d359967/packages/eve/src/execution/hitl/intake.ts#L570)). ADR-0033 already gives an anonymous caller no memory.
- Offer update and forget only when the current caller's `principalType` is `user`. A scheduled run or a service is its own requester, so no person could approve.
- A response policy that rejects also stops that person denying. eve's docs suggest allowing every `deny` if the only aim is to restrict approval.

An application can replace or remove a memory slot's tools with its own `agent/tools/<slot>.ts` ([memory](https://github.com/vercel/eve/blob/2d359967/docs/memory/index.mdx)). That is the application's code, which gnomon already trusts. An agent-wide `approval` policy can add a gate and cannot remove one.

## LangChain, LangGraph and Deep Agents

### What the pause and resume carry

`HumanInTheLoopMiddleware` raises a LangGraph `interrupt()`. The answer is `Command(resume={"decisions": [...]})`. The decision types are `approve`, `edit`, `reject` and `respond`, and none has a field for who decided. `InterruptOnConfig` has `allowed_decisions`, `description`, `args_schema` and `when`. None checks the responder ([`human_in_the_loop.py`](https://github.com/langchain-ai/langchain/blob/langchain%3D%3D1.7.0/libs/langchain_v1/langchain/agents/middleware/human_in_the_loop.py)).

`when` decides only whether to ask. It runs again on resume, and the docstring says that if it then returns `False`, "the reviewer's answer is skipped and the tool runs, even if they rejected it". An adapter must not make `when` depend on the caller.

### Who can resume, and as whom

Whoever can start a run on the thread can resume it.

On Agent Server, observed:

- With custom authentication and no authorization handler, Bob read Alice's thread and resumed it. The tool ran with `runtime.server_info.user` = Bob.
- With the single-owner `@auth.on.threads` handler from the [auth docs](https://docs.langchain.com/langsmith/auth), Bob got 404 on reading and on creating a run.
- The most specific handler wins ([auth docs](https://docs.langchain.com/langsmith/auth)). With that owner handler and also a `@auth.on.threads.create_run` handler that returned no filter, Bob got 404 on reading the thread and could still resume it and run the call.
- The resumed run's user is the resumer. The server stamps it from the current request (`langgraph_api/models/run.py` L274-L284 in the wheel). A client could not set it through `config.configurable`. A client can set `context`, as ADR-0039 says.
- A `@auth.on.threads.create_run` handler was shown the resuming user and `value["kwargs"]["command"]`, so application code can refuse a resume before the run exists.

The docs for custom auth also say Studio access is permitted by default, unless `disable_studio_auth` is set ([set up custom auth](https://docs.langchain.com/langsmith/set-up-custom-auth)).

In process there is no verified user. `server_info` is absent, and the caller is whatever the application passes. Observed: the `context` of the first `invoke` was not kept. A resume with `context={"user": "bob"}` showed Bob to the tool, and a resume with no context showed nothing.

So claims built for the resumed run are the resumer's. If Bob approves Alice's call and nothing checks, the call runs with Bob's Scopes and is recorded under Bob's ID.

### Can an adapter compare

Yes. A middleware records the caller in a private state key in `before_agent`, which does not run again on resume, and the tool call compares it with the current caller. Observed in both `interrupt_mode` values and with `create_agent` and `create_deep_agent`: Bob's approval was refused and Alice's ran.

Four things limit that simple form. All were observed.

1. **A client can skip the pause.** `Command(goto="tools")` on a paused thread ran the gated tool with no approval in the default `batched` mode, both in process and on Agent Server. The pause there belongs to a node before the tool node. LangGraph's docs say `goto` and `update` are not meant as input ([interrupts](https://docs.langchain.com/oss/python/langgraph/interrupts)), but both are accepted, and Agent Server's run API lists them. In `per_call` mode, where the pause is inside the tool call, the tool did not run.
2. **The approver and the executor can differ.** In `batched` mode, Bob approved with `interrupt_before=["tools"]`, and Alice then continued with no decision. The tool ran and the check saw Alice.
3. **A check that raises leaves the wrong answer behind.** The check raised for Bob after `interrupt()` returned. When Alice continued with no decision, `interrupt()` returned Bob's saved answer and the tool ran. Asking again in a loop fails the same way: Bob approved, Alice then answered deny, and the tool ran on Bob's answer. LangGraph matches answers to `interrupt()` calls by order ([`types.py`](https://github.com/langchain-ai/langgraph/blob/1.3.3/libs/langgraph/langgraph/types.py)). A wrong approver has to be settled with a returned refusal, never an error or a second question.
4. **A Deep Agents subagent does not get the middleware.** The general-purpose subagent inherits the main agent's `tools` and `interrupt_on`, and not its custom middleware ([`graph.py` L929-L965](https://github.com/langchain-ai/deepagents/blob/deepagents%3D%3D0.7.53/libs/deepagents/deepagents/graph.py#L929)). With the check in middleware and applied to the adapter's own tool, Bob approved the subagent's call and it ran.

### A thread writer can change state

Two more results hold wherever the check lives. Both need write access to the thread.

**Private state is not protected.** `PrivateStateAttr` hides a key from the graph's input and output. `Command(update={"turn_user": "bob"})`, `update_state` and Agent Server's `POST /threads/{id}/state` all overwrote it. With the update sent beside his approval, Bob's call passed the check. It ran with Bob's claims, so this alone gave him nothing he could not do in his own turn. Claims must come from the current run's caller and never from thread state.

**The pending call can be swapped.** Alice was shown a call. Bob replaced that message's tool call with `update_state`, and Alice then sent a plain approval. The replacement ran with Alice as the caller. Observed in `batched` mode, in `per_call` mode, and with a tool that pauses itself. On Agent Server, Bob did it through `POST /threads/{id}/state` with no authorization handler. This lets Bob choose what Alice's claims are used on, such as which of her memories is forgotten.

Two things stopped it, both run with the tool that pauses itself:

- **Resume by interrupt ID.** Alice sent `Command(resume={<id she was shown>: ...})`. The swapped call did not run, and the graph paused again showing the new arguments. The application chooses this form, so an adapter cannot require it.
- **A digest of what was shown.** The adapter's own `interrupt()` carried a digest of the arguments, and the tool ran only if the resume value returned the same one. The unchanged call ran and the swapped call was refused. An adapter can require this. The review UI has to send the digest back, and `HumanInTheLoopMiddleware`'s decision types have no field for it.

### A form that held up

The middleware records the turn's user and supplies the tool through its `tools` attribute. The tool checks the caller, pauses itself, and compares a digest.

```python
@tool
def forget(..., runtime: ToolRuntime) -> str:
    turn_user = runtime.state.get("turn_user")
    if turn_user is None or caller(runtime) != turn_user:
        return "refused: only the user of the turn can approve this"
    digest = ...  # over everything the person is shown
    answer = interrupt(...)  # HumanInTheLoopMiddleware's request shape, plus the digest
    if answer["decisions"][0]["type"] != "approve" or answer.get("digest") != digest:
        return "rejected"
    ...
```

| Case | Result |
| --- | --- |
| Bob approves Alice's call (`create_agent` and `create_deep_agent`) | Refused |
| Alice approves | Runs |
| `goto="tools"` with no approval | Does not run |
| Bob approves with `interrupt_before=["tools"]`, Alice continues | Does not run |
| The general-purpose subagent is asked to forget | It does not have the tool |
| Bob swaps the call, Alice approves with the old digest | Refused |

The first four rows ran in process and, with `create_agent`, on Agent Server, without the digest line. The subagent row ran in process, also without it. The swap row, and an unchanged call that echoed the digest, ran in process.

Where the tool shows more than its arguments, as forget shows the full text of every Episode, the digest has to cover what was shown.

If an application passes the tool in `tools=` instead, a subagent gets it without the turn's user in its state. The `turn_user is None` line should then refuse. I saw the key missing in a subagent, but did not run this form there.

A second option is a subclass of `HumanInTheLoopMiddleware` in `per_call` mode, listed beside the application's own. A second instance of the same class is rejected as a duplicate, and a subclass is accepted. It resisted `goto`, but its check is middleware, so item 4 applies, and it accepted a swapped call. `interrupt_mode` is a constructor argument in `langchain` 1.5.0. Neither 1.3.0 nor 1.4.0 has it, although 1.4.0's docstring mentions `per_call`.

## What an adapter can do in a shared space

**eve.** With the adapter's choices above, another member cannot approve. Their messages wait while the approval is open, and their button press is refused. The approved call runs as the turn's user. An application can opt into `principal: "retain"`, which lets another member's message join a running turn and shape the call before it is proposed ([security model](https://github.com/vercel/eve/blob/2d359967/docs/concepts/security-model.md)). The turn's user still has to approve it.

**LangChain and Deep Agents.** With the form above, another member who approves through the normal resume gets the call refused. The refusal uses up the pause, so the turn's user has to ask again. Keeping the request open is not safe from inside the graph (item 3). To keep it open, the application has to refuse the resume before the run starts, for example in a `create_run` handler. Another member can also end a pending approval by sending a new message. Observed with `create_agent` and `create_deep_agent`: the pending call never ran and the pause was gone.

Two more points follow from the resumed run carrying the resumer's identity. These are reasoning from the results above, not runs.

- When the current caller is not the turn's user, an adapter should do no memory work for the rest of the turn: no recall, no recording and no memory tools. Otherwise a reply to Alice's question is recorded under Bob's ID.
- An application that keeps threads private with owner handlers removes the problem in one-to-one Conversations, including the swap. In a thread that several people can write to, the check stops the wrong person approving by mistake and the digest stops a swapped call. A member can still cancel or spoil another's pending approval.

## What this means for ADR-0038

- The consequence "Whether either lets an adapter require that the approver is the user of the turn is not known" now has an answer for both.
- ADR-0038 names Deep Agents' `interrupt_on`. An adapter that relies on the application's `interrupt_on` in its default mode cannot stop a client skipping the approval. Nor can it stop a thread writer swapping the call before the approval. If that matters, the adapter has to own the pause for update and forget. It still needs a checkpointer.
- I found no way to swap a pending call in eve. The routes its HTTP channel documents send messages and answers, and none writes session state ([routes](https://github.com/vercel/eve/blob/2d359967/docs/channels/eve.mdx)). I did not test for one.
- gnomon still cannot check that a person approved.

## Not confirmed

- The production Agent Server, with its Postgres core. I ran `langgraph dev`, the in-memory build.
- What `server_info.user` is on a deployment that has no custom authentication.
- A deployed eve app. I ran `eve dev`. I did not restart or redeploy between the request and the answer.
- Real Slack, Teams or Discord. If a channel gave a typed reply and a button press different principal fields, eve would refuse the right person, not admit the wrong one.
- Memory provider tools inside an eve subagent. The subagent runs above used authored tools.
- Whether LangSmith's review screens, or any other review UI, can send a digest back.
- A `create_run` handler that refuses the wrong resumer. I saw what the handler receives, and did not write the refusal.
- Deep Agents' declarative, forked and remote subagents, beyond what `graph.py` says.
- LangChain.js and `deepagentsjs`. ADR-0042 makes the LangChain adapter Python.
