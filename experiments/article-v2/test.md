# Article test results

Exploratory article proxies on the combined index. A known link target or a current page containing a surviving positive passage earns credit. Other results have unknown relevance. See the [methods and coverage](../../docs/article-methods.md).

The Rust and offline model orders agree for 3,433 queries and 169,926 eligible pool rows. The cap is 50 distinct articles. An absent target stays in the denominator. An empty list scores zero.

| Slice | Queries | Groups | Target occurrences | Collision probes |
| --- | ---: | ---: | ---: | ---: |
| en-alias | 1,203 | 1,199 | 1,203 | 171 |
| fr-alias | 1,229 | 1,199 | 1,229 | 208 |
| en-topical | 187 | 184 | 257 | 0 |
| fr-topical | 172 | 171 | 224 | 0 |
| en-title | 354 | 354 | 354 | 60 |
| fr-title | 288 | 286 | 288 | 51 |
| all | 3,433 | 2,748 | 3,555 | 490 |

## Ranking

Primary weights the two languages and the two harder tasks equally. Pooled averages over all queries including known titles. RR is reciprocal rank, R is observed recall. The half and adaptive rows apply a different admission rule before the same early score.

| Method | Primary nDCG@10 | RR@10 | R@10 | R@50 | Top 1 | Pooled nDCG@10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Merged BM25 | 0.2841 | 0.2437 | 0.4426 | 0.6242 | 0.1497 | 0.3544 |
| Field BM25 | 0.3615 | 0.3196 | 0.5312 | 0.6678 | 0.2206 | 0.4811 |
| Fields + early | 0.3659 | 0.3249 | 0.5349 | 0.6726 | 0.2249 | 0.4879 |
| Reranked | 0.4797 | 0.4536 | 0.6049 | 0.6726 | 0.3618 | 0.6152 |
| Half + early | 0.3654 | 0.3243 | 0.5340 | 0.6772 | 0.2249 | 0.4876 |
| Adaptive + early | 0.3674 | 0.3263 | 0.5358 | 0.6786 | 0.2266 | 0.4884 |
| Query depth 4 | 0.4566 | 0.4246 | 0.5947 | 0.6726 | 0.3284 | 0.5965 |
| Query depth 6 | 0.4729 | 0.4427 | 0.6040 | 0.6726 | 0.3474 | 0.6117 |
| Query depth 7 | 0.4797 | 0.4536 | 0.6049 | 0.6726 | 0.3618 | 0.6152 |
| Cell depth 4 | 0.4551 | 0.4206 | 0.6011 | 0.6726 | 0.3137 | 0.5934 |
| Cell depth 6 | 0.4737 | 0.4441 | 0.6054 | 0.6726 | 0.3473 | 0.6131 |
| Cell depth 7 | 0.4739 | 0.4446 | 0.6026 | 0.6726 | 0.3502 | 0.6154 |
| Pure tree | 0.4797 | 0.4536 | 0.6049 | 0.6726 | 0.3618 | 0.6152 |
| Opposite weights | 0.4739 | 0.4446 | 0.6026 | 0.6726 | 0.3502 | 0.6154 |
| No explicit L1 | 0.4822 | 0.4536 | 0.6088 | 0.6726 | 0.3630 | 0.6168 |
| No title | 0.4420 | 0.4117 | 0.5799 | 0.6726 | 0.3181 | 0.5781 |
| No body | 0.4391 | 0.4013 | 0.5925 | 0.6726 | 0.3027 | 0.5598 |
| No early | 0.4697 | 0.4401 | 0.6014 | 0.6726 | 0.3449 | 0.6069 |
| No language | 0.4715 | 0.4424 | 0.5994 | 0.6726 | 0.3480 | 0.6097 |
| Navigation only | 0.4661 | 0.4377 | 0.5947 | 0.6726 | 0.3465 | 0.6108 |
| Quarter sample | 0.4686 | 0.4379 | 0.6018 | 0.6726 | 0.3460 | 0.6028 |

Query and cell refer to the two training weight schemes. Each depth and scheme uses its own validation mixing weights. Opposite weights switches only the training weights at the chosen depth and mixture. Feature ablations, the navigation-only fit and the quarter sample share the chosen full model's settings. Each sees the same 50 rows. A feature can still affect pool membership or the explicit lexical mix after its tree inputs are dropped.

### Observed nDCG@10 by task and language

| Method | en-alias | fr-alias | en-topical | fr-topical | en-title | fr-title |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Merged BM25 | 0.3353 | 0.2970 | 0.3284 | 0.1756 | 0.5995 | 0.5010 |
| Field BM25 | 0.3929 | 0.3673 | 0.4111 | 0.2748 | 0.9529 | 0.9247 |
| Fields + early | 0.4051 | 0.3724 | 0.4101 | 0.2760 | 0.9497 | 0.9363 |
| Reranked | 0.5759 | 0.5655 | 0.4329 | 0.3445 | 0.9198 | 0.8969 |
| Half + early | 0.4054 | 0.3714 | 0.4089 | 0.2759 | 0.9497 | 0.9363 |
| Adaptive + early | 0.4058 | 0.3723 | 0.4123 | 0.2792 | 0.9497 | 0.9363 |
| Query depth 4 | 0.5606 | 0.5297 | 0.4143 | 0.3218 | 0.9363 | 0.8966 |
| Query depth 6 | 0.5739 | 0.5570 | 0.4212 | 0.3393 | 0.9307 | 0.8967 |
| Query depth 7 | 0.5759 | 0.5655 | 0.4329 | 0.3445 | 0.9198 | 0.8969 |
| Cell depth 4 | 0.5489 | 0.5182 | 0.4276 | 0.3255 | 0.9574 | 0.9204 |
| Cell depth 6 | 0.5606 | 0.5552 | 0.4363 | 0.3427 | 0.9674 | 0.9204 |
| Cell depth 7 | 0.5646 | 0.5595 | 0.4223 | 0.3494 | 0.9649 | 0.9213 |
| Pure tree | 0.5759 | 0.5655 | 0.4329 | 0.3445 | 0.9198 | 0.8969 |
| Opposite weights | 0.5646 | 0.5595 | 0.4223 | 0.3494 | 0.9649 | 0.9213 |
| No explicit L1 | 0.5716 | 0.5711 | 0.4329 | 0.3531 | 0.9305 | 0.8925 |
| No title | 0.5228 | 0.5098 | 0.4232 | 0.3120 | 0.9524 | 0.8995 |
| No body | 0.5086 | 0.5037 | 0.4156 | 0.3285 | 0.8707 | 0.8627 |
| No early | 0.5740 | 0.5452 | 0.4264 | 0.3334 | 0.9238 | 0.8993 |
| No language | 0.5787 | 0.5550 | 0.4217 | 0.3305 | 0.9186 | 0.8821 |
| Navigation only | 0.5742 | 0.5625 | 0.4118 | 0.3160 | 0.9285 | 0.8846 |
| Quarter sample | 0.5542 | 0.5542 | 0.4289 | 0.3370 | 0.9198 | 0.8955 |

### Retrieval and final order

| Slice | Merged R@50 | Fields R@50 | Early R@50 | Early R@10 | Reranked R@10 | Reranked RR@10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| en-alias | 0.7174 | 0.7697 | 0.7739 | 0.6392 | 0.7298 | 0.5268 |
| fr-alias | 0.6810 | 0.7648 | 0.7673 | 0.6127 | 0.7258 | 0.5136 |
| en-topical | 0.6223 | 0.5953 | 0.6167 | 0.5007 | 0.5135 | 0.4387 |
| fr-topical | 0.4763 | 0.5412 | 0.5325 | 0.3871 | 0.4506 | 0.3352 |
| en-title | 0.9181 | 1.0000 | 1.0000 | 0.9915 | 0.9915 | 0.8958 |
| fr-title | 0.8542 | 0.9965 | 0.9965 | 0.9896 | 0.9826 | 0.8688 |

### Where known targets fall out

Each query counts once. No overlap means no known target shares a query word. Outside pool means a target shares a word but none reached the early top 50. The remaining columns require at least one target in that pool and count whether either order places a target in the top ten. Missing judgments can make observed coverage look low.

| Slice | No overlap | Outside pool | Neither at 10 | Reranker only | Early only | Both at 10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| en-alias | 21 | 251 | 41 | 121 | 12 | 757 |
| fr-alias | 36 | 250 | 45 | 145 | 6 | 747 |
| en-topical | 0 | 63 | 11 | 8 | 5 | 100 |
| fr-topical | 0 | 73 | 8 | 17 | 5 | 69 |
| en-title | 0 | 0 | 1 | 2 | 2 | 349 |
| fr-title | 0 | 1 | 1 | 1 | 3 | 282 |
| all | 57 | 638 | 107 | 294 | 33 | 2,304 |

## Paired differences

Each cell shows the first method minus the second and a 95% percentile interval. Resampling uses 10,000 paired draws of connected groups with seed 4123. Intervals condition on these labels, the fitted models and the split. There is no correction for multiple comparisons.

| Comparison | Primary Δ nDCG@10 | Δ RR@10 | Δ R@10 | Δ R@50 |
| --- | ---: | ---: | ---: | ---: |
| Field BM25 vs Merged BM25 | +0.0774 [+0.0600, +0.0950] | +0.0759 [+0.0565, +0.0957] | +0.0887 [+0.0650, +0.1120] | +0.0435 [+0.0201, +0.0671] |
| Fields + early vs Field BM25 | +0.0044 [-0.0009, +0.0096] | +0.0053 [-0.0007, +0.0113] | +0.0037 [-0.0048, +0.0118] | +0.0048 [-0.0039, +0.0137] |
| Reranked vs Fields + early | +0.1138 [+0.1020, +0.1260] | +0.1287 [+0.1146, +0.1430] | +0.0700 [+0.0551, +0.0855] | +0.0000 [+0.0000, +0.0000] |
| Reranked vs Merged BM25 | +0.1956 [+0.1771, +0.2147] | +0.2099 [+0.1884, +0.2315] | +0.1623 [+0.1388, +0.1866] | +0.0483 [+0.0241, +0.0729] |
| Adaptive + early vs Half + early | +0.0020 [+0.0002, +0.0047] | +0.0020 [+0.0001, +0.0051] | +0.0017 [+0.0000, +0.0049] | +0.0013 [+0.0000, +0.0044] |
| Reranked vs Query depth 4 | +0.0231 [+0.0164, +0.0300] | +0.0290 [+0.0208, +0.0375] | +0.0102 [+0.0006, +0.0201] | +0.0000 [+0.0000, +0.0000] |
| Reranked vs Pure tree | +0.0000 [+0.0000, +0.0000] | +0.0000 [+0.0000, +0.0000] | +0.0000 [+0.0000, +0.0000] | +0.0000 [+0.0000, +0.0000] |

| Slice | Reranked vs early nDCG@10 | Δ RR@10 | Δ R@10 |
| --- | ---: | ---: | ---: |
| en-alias | +0.1708 [+0.1552, +0.1866] | +0.1958 [+0.1776, +0.2144] | +0.0906 [+0.0728, +0.1087] |
| fr-alias | +0.1931 [+0.1766, +0.2100] | +0.2167 [+0.1978, +0.2358] | +0.1131 [+0.0949, +0.1316] |
| en-topical | +0.0228 [-0.0027, +0.0503] | +0.0273 [-0.0014, +0.0579] | +0.0127 [-0.0204, +0.0474] |
| fr-topical | +0.0685 [+0.0372, +0.1019] | +0.0750 [+0.0350, +0.1165] | +0.0635 [+0.0212, +0.1077] |
| en-title | -0.0299 [-0.0509, -0.0086] | -0.0393 [-0.0663, -0.0119] | +0.0000 [-0.0115, +0.0114] |
| fr-title | -0.0394 [-0.0639, -0.0156] | -0.0492 [-0.0798, -0.0195] | -0.0069 [-0.0215, +0.0066] |
| alias | +0.1821 [+0.1707, +0.1933] | +0.2064 [+0.1932, +0.2196] | +0.1020 [+0.0892, +0.1149] |
| topical | +0.0447 [+0.0235, +0.0664] | +0.0501 [+0.0251, +0.0755] | +0.0370 [+0.0102, +0.0657] |
| title | -0.0342 [-0.0501, -0.0185] | -0.0438 [-0.0639, -0.0238] | -0.0031 [-0.0121, +0.0049] |
| all | +0.1273 [+0.1183, +0.1363] | +0.1433 [+0.1326, +0.1540] | +0.0755 [+0.0658, +0.0854] |

| Slice | Fields vs merged Δ R@50 | Early vs fields Δ R@50 | Reranked vs merged Δ nDCG@10 |
| --- | ---: | ---: | ---: |
| en-alias | +0.0524 [+0.0321, +0.0729] | +0.0042 [-0.0008, +0.0092] | +0.2406 [+0.2196, +0.2623] |
| fr-alias | +0.0838 [+0.0627, +0.1059] | +0.0024 [-0.0039, +0.0088] | +0.2685 [+0.2478, +0.2898] |
| en-topical | -0.0270 [-0.0859, +0.0317] | +0.0214 [+0.0000, +0.0486] | +0.1046 [+0.0581, +0.1514] |
| fr-topical | +0.0649 [-0.0034, +0.1343] | -0.0087 [-0.0335, +0.0138] | +0.1689 [+0.1181, +0.2218] |
| en-title | +0.0819 [+0.0541, +0.1108] | +0.0000 [+0.0000, +0.0000] | +0.3202 [+0.2783, +0.3622] |
| fr-title | +0.1424 [+0.1033, +0.1840] | +0.0000 [+0.0000, +0.0000] | +0.3959 [+0.3494, +0.4421] |

| Full fit vs control | Primary Δ nDCG@10 | Alias Δ | Topical Δ |
| --- | ---: | ---: | ---: |
| Opposite weights | +0.0058 [-0.0003, +0.0119] | +0.0087 [+0.0043, +0.0131] | +0.0032 [-0.0078, +0.0143] |
| No explicit L1 | -0.0024 [-0.0091, +0.0040] | -0.0007 [-0.0056, +0.0043] | -0.0041 [-0.0163, +0.0077] |
| No title | +0.0378 [+0.0299, +0.0462] | +0.0544 [+0.0465, +0.0623] | +0.0207 [+0.0070, +0.0355] |
| No body | +0.0406 [+0.0325, +0.0491] | +0.0645 [+0.0557, +0.0734] | +0.0167 [+0.0029, +0.0311] |
| No early | +0.0100 [+0.0046, +0.0157] | +0.0112 [+0.0059, +0.0166] | +0.0087 [-0.0005, +0.0187] |
| No language | +0.0083 [+0.0033, +0.0133] | +0.0039 [-0.0004, +0.0083] | +0.0126 [+0.0039, +0.0216] |
| Navigation only | +0.0136 [+0.0072, +0.0204] | +0.0024 [-0.0018, +0.0066] | +0.0247 [+0.0125, +0.0373] |
| Quarter sample | +0.0111 [+0.0049, +0.0176] | +0.0164 [+0.0108, +0.0220] | +0.0057 [-0.0054, +0.0173] |

## L0 minimum-match tradeoff

Count and recall matching use validation offsets. Counts are mean eligible pages before the article cap, measured from complete match histograms. The online adaptive policy uses the count-matched setting. The other offset is diagnostic.

| Rule | Primary required words | Mean admitted | Admission recall | Admitted Δ vs half | Recall Δ vs half |
| --- | ---: | ---: | ---: | ---: | ---: |
| At least one | 1.00 | 3,610,144 | 0.9878 | — | — |
| Half | 2.61 | 676,702 | 0.9688 | — | — |
| Match count | 2.60 | 631,083 | 0.9721 | -45,620 [-84,352, -9,353] | +0.0033 [+0.0000, +0.0077] |
| Match recall | 2.62 | 612,666 | 0.9686 | -64,036 [-103,237, -27,244] | -0.0003 [-0.0045, +0.0040] |

| Slice | Half admitted | Adaptive admitted | Half recall | Adaptive recall | Half R@50 | Adaptive R@50 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| en-alias | 500,000 | 421,543 | 0.9809 | 0.9809 | 0.7772 | 0.7772 |
| fr-alias | 352,664 | 295,994 | 0.9675 | 0.9675 | 0.7673 | 0.7673 |
| en-topical | 1,301,526 | 931,139 | 0.9706 | 0.9759 | 0.6193 | 0.6247 |
| fr-topical | 552,619 | 875,655 | 0.9564 | 0.9641 | 0.5451 | 0.5451 |
| en-title | 333,583 | 235,346 | 1.0000 | 1.0000 | 1.0000 | 1.0000 |
| fr-title | 288,124 | 228,663 | 1.0000 | 1.0000 | 0.9965 | 0.9965 |

The next table is query-weighted including title controls. Changed counts queries with a different minimum from half.

| Distinct words | Queries | Changed | Half admitted | Adaptive admitted | Half recall | Adaptive recall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 848 | 0 | 17,741 | 17,741 | 0.9422 | 0.9422 |
| 2 | 1066 | 0 | 665,694 | 665,694 | 0.9962 | 0.9962 |
| 3–5 | 1138 | 234 | 429,994 | 267,268 | 0.9876 | 0.9876 |
| 6–24 | 381 | 169 | 945,985 | 829,318 | 0.9768 | 0.9829 |

## Languages and title collisions

Same wiki measures agreement with the source of the task. Mixed measures lists showing both editions. Both, other and either count hits at 10 only among tasks with an independently resolved same-title alternative in the other wiki. A shared spelling does not establish a shared entity.

| Slice and order | Same wiki at 1 | Same wiki share at 10 | Mixed at 10 | Both | Other | Either |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| en-alias Fields + early | 0.8504 | 0.8596 | 0.5919 | 0.4561 | 0.4620 | 0.5906 |
| en-alias Reranked | 0.8978 | 0.8657 | 0.5511 | 0.4795 | 0.4854 | 0.6608 |
| fr-alias Fields + early | 0.7290 | 0.7053 | 0.5777 | 0.4712 | 0.5144 | 0.6106 |
| fr-alias Reranked | 0.8120 | 0.7387 | 0.5118 | 0.4567 | 0.5048 | 0.7212 |
| en-topical Fields + early | 0.9947 | 0.9503 | 0.2727 | — | — | — |
| en-topical Reranked | 1.0000 | 0.9850 | 0.0856 | — | — | — |
| fr-topical Fields + early | 0.9942 | 0.9564 | 0.1221 | — | — | — |
| fr-topical Reranked | 1.0000 | 0.9913 | 0.0523 | — | — | — |
| en-title Fields + early | 0.9181 | 0.8829 | 0.5198 | 0.9833 | 0.9833 | 0.9833 |
| en-title Reranked | 0.9407 | 0.8888 | 0.4915 | 0.8167 | 0.8167 | 0.9667 |
| fr-title Fields + early | 0.8958 | 0.7792 | 0.5382 | 0.9804 | 0.9804 | 1.0000 |
| fr-title Reranked | 0.8750 | 0.8198 | 0.4653 | 0.8431 | 0.8824 | 1.0000 |
| all Fields + early | 0.8328 | 0.8098 | 0.5339 | 0.5816 | 0.6020 | 0.6898 |
| all Reranked | 0.8803 | 0.8316 | 0.4733 | 0.5490 | 0.5755 | 0.7592 |

## Reproduction identifiers

The [replay commands](../../docs/article-reproduction.md) define the ordering, padding and feature representation for each digest.

| Input | SHA-256 |
| --- | ---: |
| Panel | 8d23c58947bb81ed4c2da4c952defd7e8d3ff68eb3ffb9485c59c497d354a4c1 |
| L1 ID matrix | 2fc892ef4963207d70dd7cc52feaf7abe6b018b7af737e68ae35a927eb2e5c18 |
| Feature matrices | c96dca95aeefc939e339d051572aa9982515a9290ba1aa97a79618fb1ddd6b1d |
| Reranked ID matrix | 568d220a9495022efbae4a5e0bd6b26ddcfa6299ffdb7bc766a48bda7c425247 |
