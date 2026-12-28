# Session personalization models and evaluation

These are the two native CatBoost ensembles used by the optional L3
personalization stage, with the validation-selected configuration and the
cached-pool experiment results. They do not alter the default L2 model.
They were trained using synthetic sessions; category supervision depends
on simulated earlier target-page opens, not observed human clicks.
See [the implementation and evidence](../../docs/session-personalization.md).

The full snapshot-bound runtime bundle additionally requires the generated
category dictionary, category document memberships, HTML entities map and
snapshot manifest. These are deliberately not checked into Git. They can
be generated using `scripts/export_personalization.py --help` and the
original local research artifacts, or copied from the verified sandbox
bundle at `/hdd/search-engine/session-personalization-integration-20261228/bundle`.

The combined deployment uses the exact existing graded article ranker and
optional Boolean gate, the MIRACL snippet model in
`experiments/article-snippets-v1` and these two L3 models. The versioned
package `data/article-experience-v1/run` checks all bundle files and the
frozen index manifest before starting. The previous package
`data/article-graded-v1/run` remains an unchanged rollback.

Results are fixed-pool target MRR/hit@10, not general graded relevance or
real user satisfaction. Categories improved repeat-target retrieval but
not novel targets; the UI requires opt-in and starts with no session.
