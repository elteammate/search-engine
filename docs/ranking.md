# Ranked Wikipedia passage search

**Use the lexical + model setting for the question demo.** On the held-out
English and French questions it improved nDCG@10 from 0.4838 to **0.5112**
on exactly the same lexical candidates. Dropping the lexical score hurt.
Adding the dense source changed nDCG@10 for one of 590 questions after
blending and cost about 1.1 ms more at the median.

These are **exploratory results on a closed collection of 37,815 passages**.
MIRACL supplied human judgments on those original passages. This experiment
is a proxy for the larger Wikipedia project. It gives no estimate of relevance
on the current 10-million-article index or the full MIRACL collections.

[Methods and feature dictionary](ranking-methods.md) ·
[Reproduce and verify](ranking-reproduction.md) ·
[All 43 test runs](../experiments/ranking-v1/results/test.tsv) ·
[Paired intervals](../experiments/ranking-v1/results/paired.tsv)

## Try it

From this workspace on Linux x86-64, start the packaged demo.

```sh
./data/ranking-demo-v1/run
```

Open the printed loopback URL. Stop it with Ctrl+C. The launcher uses an
ephemeral port by default. The 209 MiB local package includes the exact
release binaries, validation and test evidence and the public inputs for
an offline replay. It lives under the ignored `data/` directory. A fresh
checkout needs the [rebuild steps](ranking-reproduction.md#train-and-replay).

1. Try **Quantum field theory** with the defaults. Open the score below
   a result to inspect its BM25 contributions, proximity bonus, model margin
   and rank before L2. Change **Reranking** to **Off** to see the L1 order.
2. Choose **Français** and **Trou noir**. Try **Hybrid** to see which
   sources contributed each passage and how many results overlapped.
   The lexical gate acts only on the lexical stream.
3. Compare **At least half** with the learned options. The two thresholds
   target validation averages. **Same count as half** matches the number
   of admissions on this individual query. The panel shows engine time,
   which excludes HTTP and fetching the displayed documents.

Each result is a passage. The title links to the current article. Several
passages may share that link. Highlighting and the collapsible preview are
display features. The shipped search has no answer-span or snippet model.

`web-ui --rank-demo BUNDLE` uses a separate loopback-only router. The
ordinary `web-ui INDEX`, workbench, session/trace routes, Boolean ordering,
disk layout and classic RAM search retain their [original contract](engine-foundation.md).
The ranked path never opens a Boolean directory.

## What the held-out run measured

The training source provided 4,006 questions. The [split builder](../scripts/ranking/prepare.py)
assigned whole related groups to local train, validation and test. We used
only train to fit supervised models and only validation to choose settings.
The [pre-test manifest](../experiments/ranking-v1/freeze.json) and selected
numeric models were committed at `e18aab0` before test scoring. Official
MIRACL dev and test were unused. All 590 internal test queries ran, with
zero errors, in 486 groups spanning 422 English and 168 French queries.

Each run searches one language. Macro scores give EN and FR equal weight.
nDCG@10 discounts low-ranked answers, Recall@100 counts recovered judged
positives, and Judged@10 is the fraction of ten slots with a known judgment.
The [paired table](../experiments/ranking-v1/results/paired.tsv) includes
language slices, query wins/ties/losses, 95% group bootstrap intervals and
Holm-adjusted randomization tests for ten primary macro comparisons.

| Passage ordering | EN nDCG@10 | FR nDCG@10 | Macro nDCG@10 | Recall@100 | Judged@10 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Count distinct matches | .2901 | .2454 | .2678 | .6291 | .3488 |
| Title BM25 | .3472 | .2696 | .3084 | .6195 | .4175 |
| Body BM25, untuned and tuned | .5221 | .3885 | .4553 | .8680 | .6430 |
| Body + weighted title | .5433 | .4278 | .4856 | .9057 | .6843 |
| Lexical L1, including proximity | .5424 | .4251 | .4838 | .9057 | .6846 |
| L2 model alone | .4302 | .3316 | .3809 | .9057 | .3831 |
| **Frozen lexical + L2 blend** | **.5671** | **.4552** | **.5112** | **.9057** | **.6589** |
| Dense cosine | .2079 | .2035 | .2057 | .6461 | .2598 |
| Hybrid reciprocal rank fusion | .3750 | .3355 | .3553 | .9119 | .4584 |
| Hybrid + same blend | .5671 | .4552 | .5112 | .9119 | .6588 |
| Learned count threshold → hybrid → blend | .5634 | .4534 | .5084 | .8912 | .6503 |

**L1.** The [validation grid](../experiments/ranking-v1/results/lexical-grid.tsv)
selected the untuned body settings again. Adding title evidence improved
test nDCG by .0303 [.0162, .0444]. The full-query proximity bonuses
improved validation by .0011 but lost .0018 on test. They changed the metric
on just 26 test questions. The Holm-adjusted p-value was .128. The individual
phrase and window controls are in the full table. There is little support
here for those bonuses on long natural-language questions.

**L2.** The blend added .0274 [.0166, .0380], with 226 wins, 219 ties
and 145 losses. The gains were .0247 in EN and .0301 in FR. MRR@10 went
from .4689 to .5070. The raw ranker lost .1029 [−.1318, −.0748].
Only 9.0% of the lexical top-100 slots had judgments. If we remove unknown
slots within that pool before scoring, lexical, raw L2 and blended nDCG@10
become .5797, .6259 and .6096. This reversal illustrates sensitivity to
missing judgments. It cannot tell us if the new unjudged passages were good.
The judged oracle within the fixed lexical pool scored .9150.

| Retrained L2 input | Raw nDCG@10 | With the fixed .2 blend |
| --- | ---: | ---: |
| Only L1 score | .4623 | .4849 |
| All 31 features | .3809 | .5112 |
| Exclude L1 score and rank family | .3739 | .5118 |
| Exclude coverage | .3756 | .5157 |
| Exclude title | .3629 | .5006 |
| Exclude body | .3965 | .5126 |
| Exclude positions | .3272 | .4855 |

The position family includes local word pairs and where hits first occur.
These features can fire when no entire phrase matches. Removing that family
cost .0257 in the blend. The ablations remove tree inputs only. The external
lexical term is always present in the blend. Feature families overlap.
No test-winning variant was substituted for the frozen model.

## Quorum is a retrieval decision

`M` counts lexical documents admitted to L1. Admission recall includes all
judged positives in the denominator, even ones missing from the OR set.
Every gate then uses the same L1 with a maximum of 100 returned candidates.

| L0 rule | Mean M | p95 M EN / FR | Admission recall | Mean returned | Recall@100 | nDCG@10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Any word | 15,770 | 26,684 / 10,931 | .9977 | 100.0 | .9057 | .4838 |
| Tuned by length | 11,442 | 26,426 / 10,242 | .9749 | 100.0 | .9046 | .4838 |
| At least half | 1,190 | 4,702 / 3,962 | .7958 | 85.4 | .7749 | .4526 |
| At least three quarters | 23 | 116 / 42 | .3057 | 11.7 | .3057 | .2470 |
| All words | 0.4 | 4 / 1 | .0255 | 0.4 | .0255 | .0270 |
| Learned, validation mean-count target | 1,279 | 7,265 / 2,260 | .8642 | 94.8 | .8317 | .4746 |
| Learned, validation recall target | 709 | 4,389 / 1,454 | .7970 | 88.6 | .7820 | .4624 |
| Learned, exact per-query count | 1,190 | 4,702 / 3,962 | .7610 | 85.4 | .7344 | .4444 |

- The mean-count threshold matched 1,152 versus 1,153 on validation.
  Test admissions exceeded the fixed rule by **7.5%**, outside the planned
  5% tolerance. Admission recall rose .0684 [.0318, .1046] with that extra
  work. The language shift matters. EN admitted 1,946 versus 1,332, while
  FR admitted 612 versus 1,048.
- The recall threshold gave a point difference of .0012 [−.0368, .0395].
  It admitted 481 fewer on average [311, 653 fewer], about 40% less.
  The interval on recall is too wide to establish equivalence. The gate
  still evaluated the OR matches and was slower than the simple half rule.
- Under **identical counts on every query**, learned admission recall fell
  .0347 [−.0752, .0052] and final Recall@100 fell .0405. A broad claim
  that boosting beats fixed quorum at equal cost would be unwarranted.
  [Length slices](../experiments/ranking-v1/results/length.tsv) have only
  nine three-word queries and no one- or two-word test questions.

## What the dense source added

The dense baseline is a corpus-trained 128-dimensional latent semantic
projection with exact cosine search. It needs no external model. The union
uses reciprocal rank fusion. A dense-only result can re-enter after lexical
gating. The blend computes the lexical features again on each supplied pool.

| Source budget | Unique results | Raw prefixes used | Recall@100 | nDCG@10 | Same L2 blend |
| --- | ---: | ---: | ---: | ---: | ---: |
| Lexical | 100 | 100 | .9057 | .4838 | .5112 |
| Dense | 100 | 100 | .6461 | .2057 | .3969 |
| 50 lexical + 50 dense, no refill | 83.59 | 100 | .9071 | .3550 | .5112 |
| Alternate until 100 unique | 100 | 120.83 | .9119 | .3553 | .5112 |

The refilled union consumed 60.67 lexical and 60.16 dense results on
average, including 20.83 duplicates. Relative to lexical top 100 it gained
.0285 and lost .0137 known positives per query. Recall changed by .0061
[−.0036, .0168]. Blended nDCG changed by .000009, with 589 ties.
The equal-raw comparison counts duplicates against the budget. Both
implementations still compute the component lists to depth 100. The
prefix counts measure exposure. The timings include both scans.

## Known-item diagnostic

For each language we sampled up to 100 eligible titles and 100 titles
shortened by dropping a final parenthetical qualifier. A hit means any
passage from the specified original parent. This is a synthetic lookup
test with no independently verified alias labels.

| Language and input | Queries | Lexical Hit@1 / MRR@10 | Blended Hit@1 / MRR@10 |
| --- | ---: | ---: | ---: |
| EN title | 100 | .880 / .930 | .810 / .885 |
| FR title | 100 | .830 / .887 | .780 / .852 |
| EN shortened | 100 | .760 / .844 | .710 / .798 |
| FR shortened | 92 | .739 / .805 | .707 / .775 |

The question-trained blend did worse here. Keep known-item queries separate
when deciding how to serve titles and aliases. These small, curated samples
exclude ambiguous targets and use only the restricted collection.
[All known-item results](../experiments/ranking-v1/results/known.tsv)

## Measured latency

On this host each release build served 4,224 measured first-page requests,
interleaving 11 modes over 64 validation groups per language and three
rounds. These are client milliseconds including a fresh loopback connection
and response decoding. The server and client shared two specified logical
CPUs. The numbers describe this loaded, in-memory demo at concurrency one.
p99 is particularly sensitive to host load.

| Mode | Before p50 | Final p50 | Final p95 | Final p99 |
| --- | ---: | ---: | ---: | ---: |
| Lexical | 5.66 | 3.16 | 6.08 | 6.90 |
| Fixed half | 3.48 | 1.96 | 3.46 | 5.09 |
| Learned count threshold | 16.87 | 3.07 | 6.16 | 7.53 |
| Learned recall threshold | 16.86 | 2.98 | 5.49 | 6.22 |
| Learned exact count | 17.75 | 3.15 | 6.01 | 8.17 |
| Lexical + L2 blend | 6.12 | 3.64 | 6.81 | 8.08 |
| Dense | 4.17 | 2.32 | 3.44 | 4.55 |
| Hybrid | 8.75 | 4.17 | 8.22 | 9.79 |
| Hybrid + L2 blend | 9.18 | 4.72 | 8.64 | 10.58 |

The recall-calibrated gate added 1.02 ms [.85, 1.16] to the median
versus fixed half. Blending added .48 ms [.39, .58] versus lexical.
Adding dense retrieval to the blend cost another 1.08 ms [.93, 1.17].
Mixed serial throughput was 266 requests/s, with zero measured failures.
Startup to listen took 474 ms on the final trial, with peak child RSS
about 240 MiB. No shared cache was flushed.

As a **retrospective validation sensitivity**, we assigned zero gain to
first pages that exceeded a common client deadline. At 5 ms, lexical,
dense and refilled fusion scored .391, .212 and .243 respectively. At
10 ms they scored .528, .213 and .383. This exercise used the same 128
validation queries and verified the timed first pages against their
archived IDs and scores. There was no live cancellation or latency tuning.
See [timings](../experiments/ranking-v1/results/latency.tsv),
[paired differences](../experiments/ranking-v1/results/latency-paired.tsv)
and [deadline results](../experiments/ranking-v1/results/deadlines-validation.tsv).

## Limits for the next milestone

The [four-parent audit](miracl-audit.md) found all four identities and
version drift in all four. Whether those pages still answer the questions
is unknown. Old negative passages cannot label whole current pages.
The restricted corpus excludes most possible distractors and is selected
from judgment pools. Sparse judgments may especially penalize new retrieval
methods. Grouping catches some duplicates, with no complete translation
or paraphrase mapping. No production ranking change follows from this run.

A larger test should retain the original passages for a separate
original-corpus benchmark. For current articles, build a fresh independent
set of information needs and use the [blinded assessment plan](evaluation.md)
to judge novel hits and uncertain drift. Recheck latency at the new scale.
Keep the present local test retired from model selection.
