# Injection verification table (1.1.6)

Method: inject a regression -> run the test -> confirm red -> restore -> confirm green.

| # | Injected regression | Expected red | Actual | After restore |
| --- | --- | --- | --- | --- |
| 1 | thinking.rs: code=="1210" -> "1210-REVERTED" | thinking_rejection_detection_chinese_protocol_layer | FAILED (1 passed; 1 failed) | green |
| 2 | thinking.rs: GlmEffort can_disable -> true | v103_glm5_series_gets_real_effort_tiers | FAILED | green |
| 3 | (performed by the reviewer) app.js: springCollapseHeight pin() adds one direct scrollTop write | a writer outside the family appears per frame | pin@3994 wrote 40 times per round, maxPos 22->241px | after reverting, pin@3994 disappears, maxPos back to 22 |
| 4 | (new in this version) thinking.rs: registry OpenAIReasoning can_disable -> true | guessed_dialect_never_claims_a_disable_form | FAILED | green |
| 5 | (BLOCK regression) app.js: remove the autoScroll guard of scrollScrubPin | minimal reproduction delta>0 | before the fix delta=+500 (reviewer-measured; real turn +862/+471px single frame) | after the fix delta=0, real turn detached writes 0 times |
| 6 | (second-round BLOCK) app.js: `assistant_done` detaches directly using `!nearBottom()` (drops the `wasFollowing` snapshot) | a gap>80 at the end of the turn means autoScroll=false | before the fix: 2520 chars of unrendered batch -> gap 1067, autoScroll=false, no recovery after 1.5s; real turns 4/10 stopped at 272-294px | after the fix: gap converges to 3px, autoScroll=true; real scroll-up case displacement 0px |

The point of #4: the first review round pointed out that the old fail-open test "stays green even with the implementation reverted" (the registry was false to begin with).
Now the test asserts both capability and wire, and injecting #4 turns it red, proving it has discriminating power.

Commands (reproducible):

```
# 1
perl -0pi -e 's/if code == "1210"/if code == "1210-X"/' close-core/src/thinking.rs
cargo test -p close-core --lib thinking_rejection_detection_chinese   # red
git checkout close-core/src/thinking.rs

# 4
perl -0pi -e 's/(OpenAIReasoning => Capability::new\(wire, LOW_MED_HIGH, true, )false/$1true/' close-core/src/thinking.rs
cargo test -p close-core --lib guessed_dialect   # red
git checkout close-core/src/thinking.rs
```
