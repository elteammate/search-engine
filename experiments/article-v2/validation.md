# Article validation results

Exploratory article proxies on the combined index. A known link target or a current page containing a surviving positive passage earns credit. Other results have unknown relevance. See the [methods and coverage](../../docs/article-methods.md).

The Rust and offline model orders agree for 3,222 queries and 158,551 eligible pool rows. The cap is 50 distinct articles. An absent target stays in the denominator. An empty list scores zero.

| Slice | Queries | Groups | Target occurrences | Collision probes |
| --- | ---: | ---: | ---: | ---: |
| en-alias | 1,212 | 1,204 | 1,212 | 169 |
| fr-alias | 1,191 | 1,175 | 1,191 | 188 |
| en-topical | 139 | 125 | 194 | 0 |
| fr-topical | 109 | 102 | 142 | 0 |
| en-title | 291 | 291 | 291 | 45 |
| fr-title | 280 | 277 | 280 | 43 |
| all | 3,222 | 2,603 | 3,310 | 445 |

## Ranking

Primary weights the two languages and the two harder tasks equally. Pooled averages over all queries including known titles. RR is reciprocal rank, R is observed recall. The half and adaptive rows apply a different admission rule before the same early score.

| Method | Primary nDCG@10 | RR@10 | R@10 | R@50 | Top 1 | Pooled nDCG@10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Merged BM25 | 0.2582 | 0.2180 | 0.4045 | 0.5868 | 0.1348 | 0.3361 |
| Field BM25 | 0.3338 | 0.2967 | 0.4932 | 0.6451 | 0.2026 | 0.4748 |
| Fields + early | 0.3357 | 0.2975 | 0.4950 | 0.6398 | 0.2019 | 0.4824 |
| Reranked | 0.4391 | 0.4098 | 0.5732 | 0.6398 | 0.3165 | 0.5976 |
| Half + early | 0.3355 | 0.2971 | 0.4942 | 0.6413 | 0.2019 | 0.4826 |
| Adaptive + early | 0.3351 | 0.2967 | 0.4938 | 0.6402 | 0.2017 | 0.4823 |
| Query depth 4 | 0.4256 | 0.3969 | 0.5633 | 0.6398 | 0.3033 | 0.5840 |
| Query depth 6 | 0.4371 | 0.4084 | 0.5706 | 0.6398 | 0.3137 | 0.5953 |
| Query depth 7 | 0.4391 | 0.4098 | 0.5732 | 0.6398 | 0.3165 | 0.5976 |
| Cell depth 4 | 0.4241 | 0.3948 | 0.5636 | 0.6398 | 0.2998 | 0.5824 |
| Cell depth 6 | 0.4323 | 0.4049 | 0.5638 | 0.6398 | 0.3134 | 0.5965 |
| Cell depth 7 | 0.4313 | 0.4078 | 0.5537 | 0.6398 | 0.3186 | 0.6003 |
| Pure tree | 0.4391 | 0.4098 | 0.5732 | 0.6398 | 0.3165 | 0.5976 |
| Opposite weights | 0.4313 | 0.4078 | 0.5537 | 0.6398 | 0.3186 | 0.6003 |
| No explicit L1 | 0.4384 | 0.4148 | 0.5607 | 0.6398 | 0.3316 | 0.5986 |
| No title | 0.4094 | 0.3761 | 0.5513 | 0.6398 | 0.2785 | 0.5596 |
| No body | 0.4053 | 0.3764 | 0.5429 | 0.6398 | 0.2865 | 0.5519 |
| No early | 0.4350 | 0.4077 | 0.5697 | 0.6398 | 0.3150 | 0.5928 |
| No language | 0.4370 | 0.4105 | 0.5659 | 0.6398 | 0.3167 | 0.5948 |
| Navigation only | 0.4308 | 0.3982 | 0.5695 | 0.6398 | 0.3044 | 0.5959 |
| Quarter sample | 0.4266 | 0.3997 | 0.5562 | 0.6398 | 0.3065 | 0.5864 |

Query and cell refer to the two training weight schemes. Each depth and scheme uses its own validation mixing weights. Opposite weights switches only the training weights at the chosen depth and mixture. Feature ablations, the navigation-only fit and the quarter sample share the chosen full model's settings. Each sees the same 50 rows. A feature can still affect pool membership or the explicit lexical mix after its tree inputs are dropped.

### Observed nDCG@10 by task and language

| Method | en-alias | fr-alias | en-topical | fr-topical | en-title | fr-title |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Merged BM25 | 0.3098 | 0.2900 | 0.2287 | 0.2042 | 0.5649 | 0.5134 |
| Field BM25 | 0.4004 | 0.3643 | 0.2944 | 0.2763 | 0.9539 | 0.9355 |
| Fields + early | 0.4126 | 0.3734 | 0.2977 | 0.2591 | 0.9553 | 0.9360 |
| Reranked | 0.5542 | 0.5499 | 0.3116 | 0.3409 | 0.9150 | 0.9004 |
| Half + early | 0.4130 | 0.3735 | 0.2981 | 0.2576 | 0.9553 | 0.9360 |
| Adaptive + early | 0.4124 | 0.3733 | 0.2971 | 0.2576 | 0.9553 | 0.9360 |
| Query depth 4 | 0.5461 | 0.5183 | 0.3169 | 0.3211 | 0.9298 | 0.9031 |
| Query depth 6 | 0.5544 | 0.5443 | 0.3121 | 0.3378 | 0.9130 | 0.8998 |
| Query depth 7 | 0.5542 | 0.5499 | 0.3116 | 0.3409 | 0.9150 | 0.9004 |
| Cell depth 4 | 0.5379 | 0.5081 | 0.3194 | 0.3311 | 0.9582 | 0.9285 |
| Cell depth 6 | 0.5460 | 0.5380 | 0.3184 | 0.3270 | 0.9581 | 0.9310 |
| Cell depth 7 | 0.5507 | 0.5449 | 0.3092 | 0.3205 | 0.9571 | 0.9329 |
| Pure tree | 0.5542 | 0.5499 | 0.3116 | 0.3409 | 0.9150 | 0.9004 |
| Opposite weights | 0.5507 | 0.5449 | 0.3092 | 0.3205 | 0.9571 | 0.9329 |
| No explicit L1 | 0.5529 | 0.5524 | 0.3112 | 0.3373 | 0.9188 | 0.9047 |
| No title | 0.5126 | 0.4862 | 0.3222 | 0.3167 | 0.9317 | 0.9007 |
| No body | 0.4983 | 0.5081 | 0.2947 | 0.3202 | 0.8575 | 0.8707 |
| No early | 0.5521 | 0.5412 | 0.3140 | 0.3327 | 0.9141 | 0.8946 |
| No language | 0.5577 | 0.5441 | 0.3083 | 0.3377 | 0.9097 | 0.8866 |
| Navigation only | 0.5559 | 0.5501 | 0.3123 | 0.3049 | 0.9073 | 0.8951 |
| Quarter sample | 0.5443 | 0.5352 | 0.3058 | 0.3211 | 0.9073 | 0.8949 |

### Retrieval and final order

| Slice | Merged R@50 | Fields R@50 | Early R@50 | Early R@10 | Reranked R@10 | Reranked RR@10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| en-alias | 0.6955 | 0.7665 | 0.7682 | 0.6378 | 0.7063 | 0.5051 |
| fr-alias | 0.6591 | 0.7582 | 0.7615 | 0.6003 | 0.7162 | 0.4959 |
| en-topical | 0.5416 | 0.4916 | 0.4988 | 0.3855 | 0.4071 | 0.2979 |
| fr-topical | 0.4511 | 0.5642 | 0.5306 | 0.3563 | 0.4633 | 0.3403 |
| en-title | 0.8900 | 0.9966 | 1.0000 | 0.9966 | 0.9897 | 0.8903 |
| fr-title | 0.8643 | 1.0000 | 1.0000 | 0.9821 | 0.9857 | 0.8717 |

### Where known targets fall out

Each query counts once. No overlap means no known target shares a query word. Outside pool means a target shares a word but none reached the early top 50. The remaining columns require at least one target in that pool and count whether either order places a target in the top ten. Missing judgments can make observed coverage look low.

| Slice | No overlap | Outside pool | Neither at 10 | Reranker only | Early only | Both at 10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| en-alias | 24 | 257 | 54 | 104 | 21 | 752 |
| fr-alias | 40 | 244 | 43 | 149 | 11 | 704 |
| en-topical | 1 | 62 | 9 | 6 | 3 | 58 |
| fr-topical | 0 | 45 | 5 | 13 | 1 | 45 |
| en-title | 0 | 0 | 0 | 1 | 3 | 287 |
| fr-title | 0 | 0 | 1 | 4 | 3 | 272 |
| all | 65 | 608 | 112 | 277 | 42 | 2,118 |

## Paired differences

Each cell shows the first method minus the second and a 95% percentile interval. Resampling uses 10,000 paired draws of connected groups with seed 4123. Intervals condition on these labels, the fitted models and the split. There is no correction for multiple comparisons.

| Comparison | Primary Δ nDCG@10 | Δ RR@10 | Δ R@10 | Δ R@50 |
| --- | ---: | ---: | ---: | ---: |
| Field BM25 vs Merged BM25 | +0.0757 [+0.0566, +0.0950] | +0.0786 [+0.0563, +0.1007] | +0.0887 [+0.0617, +0.1154] | +0.0583 [+0.0292, +0.0866] |
| Fields + early vs Field BM25 | +0.0018 [-0.0029, +0.0063] | +0.0009 [-0.0049, +0.0059] | +0.0018 [-0.0082, +0.0112] | -0.0054 [-0.0152, +0.0030] |
| Reranked vs Fields + early | +0.1034 [+0.0900, +0.1176] | +0.1123 [+0.0964, +0.1291] | +0.0782 [+0.0588, +0.0974] | +0.0000 [+0.0000, +0.0000] |
| Reranked vs Merged BM25 | +0.1810 [+0.1608, +0.2009] | +0.1918 [+0.1687, +0.2153] | +0.1687 [+0.1401, +0.1968] | +0.0529 [+0.0227, +0.0820] |
| Adaptive + early vs Half + early | -0.0005 [-0.0012, +0.0001] | -0.0004 [-0.0013, +0.0001] | -0.0004 [-0.0013, +0.0004] | -0.0011 [-0.0024, -0.0002] |
| Reranked vs Query depth 4 | +0.0135 [+0.0060, +0.0211] | +0.0129 [+0.0031, +0.0227] | +0.0099 [-0.0019, +0.0224] | +0.0000 [+0.0000, +0.0000] |
| Reranked vs Pure tree | +0.0000 [+0.0000, +0.0000] | +0.0000 [+0.0000, +0.0000] | +0.0000 [+0.0000, +0.0000] | +0.0000 [+0.0000, +0.0000] |

| Slice | Reranked vs early nDCG@10 | Δ RR@10 | Δ R@10 |
| --- | ---: | ---: | ---: |
| en-alias | +0.1417 [+0.1267, +0.1567] | +0.1633 [+0.1459, +0.1808] | +0.0685 [+0.0509, +0.0862] |
| fr-alias | +0.1765 [+0.1597, +0.1937] | +0.1941 [+0.1748, +0.2138] | +0.1159 [+0.0966, +0.1358] |
| en-topical | +0.0139 [-0.0134, +0.0428] | +0.0134 [-0.0204, +0.0488] | +0.0216 [-0.0213, +0.0647] |
| fr-topical | +0.0818 [+0.0412, +0.1247] | +0.0782 [+0.0315, +0.1291] | +0.1070 [+0.0492, +0.1653] |
| en-title | -0.0403 [-0.0660, -0.0154] | -0.0509 [-0.0833, -0.0196] | -0.0069 [-0.0211, +0.0066] |
| fr-title | -0.0356 [-0.0629, -0.0093] | -0.0483 [-0.0812, -0.0162] | +0.0036 [-0.0148, +0.0224] |
| alias | +0.1589 [+0.1477, +0.1704] | +0.1786 [+0.1655, +0.1918] | +0.0920 [+0.0789, +0.1054] |
| topical | +0.0437 [+0.0197, +0.0690] | +0.0419 [+0.0133, +0.0724] | +0.0591 [+0.0233, +0.0949] |
| title | -0.0380 [-0.0567, -0.0200] | -0.0496 [-0.0727, -0.0277] | -0.0018 [-0.0135, +0.0100] |
| all | +0.1152 [+0.1056, +0.1248] | +0.1276 [+0.1165, +0.1390] | +0.0728 [+0.0624, +0.0834] |

| Slice | Fields vs merged Δ R@50 | Early vs fields Δ R@50 | Reranked vs merged Δ nDCG@10 |
| --- | ---: | ---: | ---: |
| en-alias | +0.0710 [+0.0503, +0.0923] | +0.0017 [-0.0041, +0.0073] | +0.2444 [+0.2231, +0.2659] |
| fr-alias | +0.0991 [+0.0774, +0.1215] | +0.0034 [-0.0033, +0.0100] | +0.2599 [+0.2388, +0.2818] |
| en-topical | -0.0500 [-0.1188, +0.0183] | +0.0072 [+0.0000, +0.0240] | +0.0829 [+0.0426, +0.1245] |
| fr-topical | +0.1131 [+0.0249, +0.2000] | -0.0336 [-0.0692, -0.0056] | +0.1367 [+0.0761, +0.1974] |
| en-title | +0.1065 [+0.0722, +0.1429] | +0.0034 [+0.0000, +0.0110] | +0.3501 [+0.3034, +0.3977] |
| fr-title | +0.1357 [+0.0969, +0.1777] | +0.0000 [+0.0000, +0.0000] | +0.3870 [+0.3395, +0.4354] |

| Full fit vs control | Primary Δ nDCG@10 | Alias Δ | Topical Δ |
| --- | ---: | ---: | ---: |
| Opposite weights | +0.0078 [+0.0005, +0.0154] | +0.0042 [-0.0002, +0.0088] | +0.0103 [-0.0036, +0.0243] |
| No explicit L1 | +0.0007 [-0.0062, +0.0079] | -0.0006 [-0.0056, +0.0044] | +0.0018 [-0.0109, +0.0151] |
| No title | +0.0297 [+0.0206, +0.0385] | +0.0526 [+0.0444, +0.0606] | +0.0047 [-0.0106, +0.0200] |
| No body | +0.0338 [+0.0247, +0.0433] | +0.0489 [+0.0401, +0.0577] | +0.0185 [+0.0029, +0.0349] |
| No early | +0.0041 [-0.0030, +0.0118] | +0.0053 [+0.0002, +0.0106] | +0.0022 [-0.0111, +0.0164] |
| No language | +0.0022 [-0.0036, +0.0082] | +0.0011 [-0.0031, +0.0055] | +0.0032 [-0.0073, +0.0145] |
| Navigation only | +0.0084 [+0.0020, +0.0150] | -0.0009 [-0.0051, +0.0032] | +0.0155 [+0.0038, +0.0275] |
| Quarter sample | +0.0125 [+0.0061, +0.0193] | +0.0123 [+0.0065, +0.0179] | +0.0120 [+0.0001, +0.0243] |

## L0 minimum-match tradeoff

Count and recall matching use validation offsets. Counts are mean eligible pages before the article cap, measured from complete match histograms. The online adaptive policy uses the count-matched setting. The other offset is diagnostic.

| Rule | Primary required words | Mean admitted | Admission recall | Admitted Δ vs half | Recall Δ vs half |
| --- | ---: | ---: | ---: | ---: | ---: |
| At least one | 1.00 | 3,675,103 | 0.9849 | — | — |
| Half | 2.58 | 705,995 | 0.9742 | — | — |
| Match count | 2.55 | 707,355 | 0.9743 | +1,360 [-48,468, +48,406] | +0.0000 [-0.0010, +0.0013] |
| Match recall | 2.59 | 679,183 | 0.9743 | -26,813 [-76,550, +21,245] | +0.0000 [-0.0010, +0.0013] |

| Slice | Half admitted | Adaptive admitted | Half recall | Adaptive recall | Half R@50 | Adaptive R@50 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| en-alias | 545,171 | 485,361 | 0.9785 | 0.9777 | 0.7690 | 0.7673 |
| fr-alias | 355,323 | 306,348 | 0.9631 | 0.9622 | 0.7624 | 0.7615 |
| en-topical | 1,210,883 | 950,927 | 0.9706 | 0.9724 | 0.4970 | 0.4952 |
| fr-topical | 712,606 | 1,086,785 | 0.9847 | 0.9847 | 0.5367 | 0.5367 |
| en-title | 409,351 | 308,319 | 1.0000 | 1.0000 | 1.0000 | 1.0000 |
| fr-title | 248,455 | 183,848 | 1.0000 | 1.0000 | 1.0000 | 1.0000 |

The next table is query-weighted including title controls. Changed counts queries with a different minimum from half.

| Distinct words | Queries | Changed | Half admitted | Adaptive admitted | Half recall | Adaptive recall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 821 | 0 | 15,445 | 15,445 | 0.9367 | 0.9367 |
| 2 | 1098 | 0 | 731,881 | 731,881 | 0.9936 | 0.9936 |
| 3–5 | 1033 | 248 | 428,033 | 287,191 | 0.9862 | 0.9845 |
| 6–24 | 270 | 120 | 963,585 | 859,264 | 0.9907 | 0.9907 |

## Languages and title collisions

Same wiki measures agreement with the source of the task. Mixed measures lists showing both editions. Both, other and either count hits at 10 only among tasks with an independently resolved same-title alternative in the other wiki. A shared spelling does not establish a shared entity.

| Slice and order | Same wiki at 1 | Same wiki share at 10 | Mixed at 10 | Both | Other | Either |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| en-alias Fields + early | 0.8779 | 0.8609 | 0.5916 | 0.4675 | 0.5089 | 0.5740 |
| en-alias Reranked | 0.9026 | 0.8666 | 0.5487 | 0.5148 | 0.5207 | 0.6509 |
| fr-alias Fields + early | 0.7464 | 0.7028 | 0.5777 | 0.4468 | 0.4734 | 0.5691 |
| fr-alias Reranked | 0.7825 | 0.7314 | 0.5013 | 0.4468 | 0.4947 | 0.6809 |
| en-topical Fields + early | 0.9928 | 0.9547 | 0.2662 | — | — | — |
| en-topical Reranked | 1.0000 | 0.9806 | 0.1151 | — | — | — |
| fr-topical Fields + early | 1.0000 | 0.9376 | 0.1743 | — | — | — |
| fr-topical Reranked | 1.0000 | 0.9725 | 0.0917 | — | — | — |
| en-title Fields + early | 0.9416 | 0.8787 | 0.5292 | 0.9778 | 1.0000 | 1.0000 |
| en-title Reranked | 0.9485 | 0.8918 | 0.5017 | 0.9111 | 0.9111 | 0.9778 |
| fr-title Fields + early | 0.8929 | 0.7896 | 0.5000 | 1.0000 | 1.0000 | 1.0000 |
| fr-title Reranked | 0.8964 | 0.8250 | 0.4429 | 0.8605 | 0.8837 | 1.0000 |
| all Fields + early | 0.8454 | 0.8045 | 0.5447 | 0.5618 | 0.5910 | 0.6562 |
| all Reranked | 0.8693 | 0.8238 | 0.4836 | 0.5596 | 0.5843 | 0.7303 |

## Reproduction identifiers

The [replay commands](../../docs/article-reproduction.md) define the ordering, padding and feature representation for each digest.

| Input | SHA-256 |
| --- | ---: |
| Panel | 788275fbad53405fdb7b430ebe7a28b312d8293815c14facaa3a021282166bfb |
| L1 ID matrix | 5d4e5fbc7ebc79af7ebe4c6e9ce0c1773eabf5ada687688bd25d7c8576fd1d9a |
| Feature matrices | 715139155cc11674f8b66e6657c9b703abb53a3476bc83b5d477f8bc1192976c |
| Reranked ID matrix | 4ecd7877d77a99fc87a142b355b0acfb2d2f5355bab1e1342899fd67a08738ab |
