---
node_id: authored-prs-acknowledge-threads
title: "A PR leaves \"Needs you\" once the operator has dealt with its review threads"
grain: goal
status: done
parent_id: null
plan_docs: [".claude/plans/authored-prs-acknowledge-threads-fixup.md"]
created: 2026-12-03
updated: 2026-12-03
---
# PRD: A PR leaves "Needs you" once the operator has dealt with its review threads

**Author:** Ada
**Status:** Draft for the operator. See "Decisions for the operator" before Archie picks it up.
**Source:** bug `.claude/bugs/open/2026-12-03-overview-keeps-a-pr-in-needs-you-after-tell-when-its-only-open-item-is-an-unresolved-review-thread.md` (Carefeed/infrastructure#80).
**Reference:** `docs/authored-prs.md` (Tell, auto-tell, attention key, excluded organisations).

## Problem

In the Mother overview's list of his own PRs, a PR whose only open item is an unresolved review thread stays in **Needs you** no matter what the operator does in Nostromo. Telling the owning focus clears "new comments" but never "unresolved threads". The real case: an approved, green PR with one inline comment that was only praise sat in Needs you until someone resolved the thread on GitHub by hand.

Root cause (verified on `origin/main` c6ebd919): the group rule puts a PR in Needs you for `unresolved_threads > 0` with no reference to the told time, while new comments are counted only after max(last commit, told time). An inline comment counts as both, so Tell clears one reason and the other holds the PR. Two facts shape the fix:

- The told record (one per PR: focus, time, attention key; persisted, survives restart) is written both by the operator's Tell click **and by auto-tell**. So with auto-tell on, the agent being told already clears "new comments" from Needs you today, although the operator has seen nothing.
- A reply in a thread, or a new thread, already arrives as a review with comments, so it already shows as a new comment after the told time. What is missing is only "this old, still unresolved thread has been dealt with".

## Audience

The operator, at his Mac, scanning Needs you between tasks to find what is waiting on him. Needs you is only useful if it empties when he has dealt with something. A row stuck there for a thread with nothing to do trains him to ignore the group.

## Options compared

- **(a) Tell resolves the threads on GitHub. Rejected.** The module's only GitHub writes today are Merge and enqueue, each one deliberate gesture with its own gate. Resolving threads is reversible, and the token can probably do it. But the reviewer sees "Hammer resolved this conversation" with no reply, at the moment the work is only being *handed off*, before anyone has addressed it. On teams where the reviewer resolves their own thread, that is rude or worse. It also does nothing for the praise case unless he Tells an agent about a compliment.
- **(c) The told focus resolves threads itself. Not a product fix.** An agent that has actually addressed a thread may reply and resolve it as part of its work, and that is fine. But the agent still acts as him on GitHub, and the praise case still needs a focus. Needs you should not depend on an agent's judgement.
- **(b)/(d) Nostromo's own acknowledgement. Recommended.** (b) and (d) are one design. A single acknowledgement time per PR is enough: a thread counts only while it is unresolved **and** has activity newer than that time. No thread ids, no GitHub write.

## The experience

1. A PR in Needs you lists its reasons as today (for example "1 new comment · 1 unresolved").
2. The operator either **Tells** the owning focus (as today) or presses **Mark as handled** on the row. Mark as handled tells no one. It is for "I've seen this, nothing to do".
3. Either gesture acknowledges the PR's current comments and unresolved threads. If nothing else holds it (failing checks, changes requested, a conflict), the PR moves to the group its other facts give (Ready for the reported case) on the next update, with no GitHub refresh needed.
4. The acknowledged thread is still visible, quietly: the row reads "1 unresolved (seen)" in whatever group it is in, so he does not forget a reviewer may be waiting.
5. If someone other than him replies in any thread, or opens a new one, after the acknowledgement, the PR returns to Needs you with the plain "unresolved" reason. Resolving the thread on GitHub clears it, as today.
6. A new commit does not acknowledge anything. Pushing code is not answering a reviewer.

**Praise vs a real request.** The daemon cannot tell them apart and must not try: it never holds comment text, and classifying prose would break the module's closed-facts rule. The product's answer is that **his acknowledgement is the judgement.** A real request usually comes with the **Changes requested** review state, and that keeps the PR in Needs you whatever he acknowledges, until the reviewer changes it on GitHub.

**Auto-tell is not acknowledgement.** "Needs you" means needs the operator. The focus being told automatically is not the operator having looked. Only his two gestures acknowledge (see Decision 1).

## Acceptance criteria

1. **Reported case.** An open, approved PR, checks passing, one unresolved thread whose only comment is by a reviewer, is in Needs you. After the operator's Tell, or after Mark as handled, it is in Ready, and the row still reports 1 unresolved thread, marked as seen.
2. **Mark as handled tells no one.** It sends no message to any focus, makes no GitHub request, and does not change the told record or raise or clear a pill.
3. **Reply after acknowledgement.** A comment in an acknowledged thread by someone other than the PR author, timestamped after the acknowledgement, returns the PR to Needs you. A reply by the operator himself does not.
4. **New thread after acknowledgement.** A new unresolved thread opened by someone other than the PR author after the acknowledgement returns the PR to Needs you.
5. **New commit.** A commit pushed after the acknowledgement, with no new comment, leaves the PR out of Needs you. A commit pushed with an unacknowledged unresolved thread leaves it in Needs you (as today).
6. **Resolved on GitHub.** Resolving the last unresolved thread on GitHub drops the thread reason at the next read, whether or not it was acknowledged.
7. **Other reasons are untouched.** Acknowledgement never removes a PR from Needs you while it has a failing check, a Changes requested review, or a conflict with its base.
8. **Auto-tell.** With automatic notices on, a focus told about a PR with an unresolved thread does not take the PR out of Needs you. The operator's Tell click does.
9. **Restart.** An acknowledgement survives a daemon restart: the PR does not return to Needs you without new activity.
10. **Upgrade, no re-tell storm.** On first start after the upgrade, no PR raises a pill or is auto-told that would not have been before the upgrade. Existing told records keep matching: the attention key of every PR is unchanged.
11. **Older Mac app.** An app without this change shows the daemon's new grouping and the same thread count as today, offers no Mark as handled, and decodes every row.
12. **Excluded organisations.** Mark as handled on an excluded owner's PR is refused like the other verbs (`unknown_pr`), and nothing about it is written to disk or logged. Acknowledgements of an owner excluded later are forgotten at start, like told records.
13. **Closed facts.** The Mark as handled answer and any log line it causes carry codes, repo and number only. No comment text, title or GitHub-authored string reaches a log or an answer.
14. **Operator only.** Mark as handled is honoured only from the verified operator app (plain local client `not_operator_app`, TCP peer `requires_secure_connection`), behind the same human-gesture check as Tell.
15. **Budget.** A refresh makes no more GitHub requests than today. Merge behaviour and its gates are unchanged by any regrouping.

## In scope

- The thread rule above, a Mark as handled action on the Mac row, the "(seen)" display, persistence alongside told records.

## Out of scope

- Any GitHub write (resolving, replying, reacting). That is option (a), rejected.
- Classifying comment content, or treating bot and human threads differently beyond today's rules.
- Telling the focus to resolve threads (option (c)). Agents may still do it as part of their own work.
- The phone and other surfaces. The authored-PR list is operator-app only today.
- Undo for Mark as handled. New activity brings the PR back. Undo can come later if needed.
- Per-thread acknowledgement, and special handling for outdated threads (later, see Decision 3).

## Product risks

- **Forgotten reviewers.** An acknowledged real request could go unanswered. Mitigations: "(seen)" stays on the row, any reply brings the PR back, and Changes requested is never overridden.
- **Mark as handled as a reflex.** If he presses it to empty the group, Needs you becomes noise of a different kind. It acknowledges only what exists now, so the next reply still reaches him.

## Decisions for the operator

1. **Does auto-tell count as acknowledgement?** *Recommend:* no, for threads **and** comments. Needs you means you, so this also stops auto-tell from clearing "new comments" from Needs you, which it does today. *Alternative:* any told record acknowledges, auto-tell included. This is smaller and matches today's comment behaviour, but with auto-tell on, a reviewer's thread can leave Needs you without you ever seeing it.
2. **Upgrade: do existing told records count as acknowledgements?** *Recommend:* yes, for a told record written before the upgrade (its source cannot be known). The reported-type PRs leave Needs you on upgrade, and no pill or notice fires either way (criterion 10). *Alternative:* no. Those PRs stay in Needs you until you press Mark as handled once on each.
3. **Outdated threads (on lines a later commit changed).** *Recommend:* count them the same as other threads for now. The reviewer may still be waiting, and the row says so. *Alternative:* an outdated unresolved thread never forces Needs you (it still shows on the row). This assumes the push addressed it, and the daemon would need to read the outdated flag, which it does not read today.
4. **Name and placement of the gesture.** *Recommend:* "Mark as handled", on rows in Needs you whose reasons include comments or threads, next to Tell. *Alternative:* fold it into Tell's menu as "Handled, don't tell".

## Addendum, 2026-12-03: operator decisions

The operator agreed with all four recommendations:

1. Auto-tell does NOT count as acknowledgement, for threads and for comments alike (this changes today's comment behaviour).
2. On upgrade, existing told records count as acknowledgements, once.
3. Outdated threads count like any other thread for now.
4. The gesture is a "Mark as handled" button beside Tell, on Needs you rows whose reasons include comments or threads.

He also asked: "Along with the mark as handled button, can the agent also trigger that same action?" Yes, with these limits (coordinator's proposal, to be confirmed by the operator before merge):

- A tool the agent calls for a PR that ITS OWN focus owns (the focus the overview row belongs to, the same one Tell reaches). Another focus's PR is refused with a closed-list code. Until MCP caller identity is verified (plan `mcp-caller-identity.md`) that ownership check rests on a self-declared tag; say so in the docs. The worst outcome of a false claim is a row leaving Needs you while still showing its threads.
- It records the same acknowledgement time as the button, plus WHO acknowledged: operator or agent (the focus tag). The row reads "1 unresolved (handled by <focus>)" rather than "(seen)", so the operator can tell his own acknowledgement from an agent's.
- The same things bring the PR back as for the button: a new reply, a new thread. Changes requested still keeps the PR in Needs you whatever an agent says.
- The Tell message says the agent may mark the PR handled once it has replied to or dealt with every thread, and not before.
- Audited (who, PR, head, time; no comment text). Never available to a paired device's agent path or a peer daemon.
