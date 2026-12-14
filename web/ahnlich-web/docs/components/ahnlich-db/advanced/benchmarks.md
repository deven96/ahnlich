---
title: Benchmarks
sidebar_label: Benchmarks
description: End-to-end Ahnlich DB search and indexing results on a 16-vCPU Linux VM.
---

# Ahnlich DB benchmarks

In paired 1M-scale tests on a 16-vCPU Linux VM with 16 concurrent clients, Ahnlich DB reached **2,516 QPS at 87.06% Recall@100** on Cohere 1M, **2,774 QPS at 93.58%** on LAION 1M, and **2,203 QPS at 71.19%** on GIST 1M. These were unfiltered, top-100 HNSW searches using INT8 traversal and float32 reranking.

## Test setup

| Setting | Value |
| --- | --- |
| VM | Google Cloud `e2-standard-16`, 16 vCPUs, 64 GB RAM, Linux x86-64 |
| Harness | [VectorDBBench](https://github.com/zilliztech/VectorDBBench) with the Ahnlich adapter from our fork |
| Request | One query vector per gRPC `GetSimN` call, returning up to 100 results |
| Search load | 16 concurrent clients on the same VM as the DB, connecting over loopback |
| HNSW settings | `m=16`, `m_zero=32`, `ef_construction=200`, `ef_search=100` unless specified |
| Search timing | 60-second measurement per phase for the paired experiments |

QPS counts completed queries per second. Recall@100 is the mean fraction of the exact top 100 neighbours returned per query. The p99 latency is measured at the client. DB CPU per query divides server CPU time by completed queries, and peak RSS is sampled server memory during the timed search. The chart and tables use end-to-end gRPC measurements.

## INT8 HNSW search

[Ahnlich DB v0.4.4](https://github.com/deven96/ahnlich/releases/tag/bin/db/v0.4.4) uses INT8 scores for HNSW traversal by default on supported AVX2 hosts. It retains the original float32 vectors and reranks the shortlist using the original metric. The INT8 buffers use additional memory, and the approximate traversal can change which neighbours make the shortlist. The measurements below used development builds for the change that shipped in v0.4.4. [Implementation and experiment notes](https://github.com/deven96/ahnlich/pull/453)

| Dataset | Metric | Source rows | Dimensions | Stored vectors | Filtered matches |
| --- | --- | ---: | ---: | ---: | ---: |
| Cohere 1M | Cosine | 1,000,000 | 768 | 999,919 | 10,000 |
| LAION 1M subset | Dot product | 1,000,000 | 768 | 985,986 | 98,575 |
| GIST 1M | Euclidean | 1,000,000 | 960 | 982,694 | 98,170 |

Ahnlich uses vectors as keys, so identical vectors share one entry. Cohere uses the VectorDBBench ground truth for the unfiltered case and predicate-specific ground truth for the filtered case. The LAION fixture uses the first million vectors of the 5M corpus. For LAION and GIST, recall uses 512 queries with exact ground truth computed against the stored vectors or the matching subset. Filters match about 1% of Cohere and 10% of LAION and GIST.

Each row shows the fastest recorded INT8 phase and the float32 phase paired with it. Both phases started from the same graph in fresh DB processes. All metrics in a row come from that pair. Throughput varied across repeats.

| Dataset | Matching vectors | QPS | Recall@100 | p99 latency (ms) | DB CPU (ms/query) | Peak DB RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Cohere 1M | All | 2,162.23 → **2,516.12** (+16.4%) | 87.38% → 87.06% | 11.27 → 10.35 | 4.46 → 3.53 | 10,267 → 11,137 |
| Cohere 1M | 10,000 | 74.33 → **113.63** (+52.9%) | 96.91% → 95.79% | 295.50 → 191.07 | 205.54 → 132.56 | 10,365 → 11,135 |
| LAION 1M | All | 2,257.67 → **2,774.30** (+22.9%) | 94.49% → 93.58% | 10.86 → 9.30 | 4.29 → 3.09 | 10,221 → 10,952 |
| LAION 1M | 98,575 | 334.62 → **392.48** (+17.3%) | 97.44% → 96.52% | 61.57 → 63.32 | 42.64 → 35.92 | 10,284 → 11,008 |
| GIST 1M | All | 1,617.18 → **2,203.47** (+36.3%) | 71.13% → 71.19% | 17.27 → 11.20 | 6.49 → 4.23 | 10,054 → 11,044 |
| GIST 1M | 98,170 | 251.87 → **354.44** (+40.7%) | 89.85% → 89.81% | 127.70 → 57.52 | 57.13 → 39.89 | 10,097 → 11,089 |

The filtered LAION case varied most. Its two fresh-process INT8 phases measured 204 and 392 QPS. A follow-up that alternated scorers within the same DB process measured 388–398 QPS for INT8 and 250–328 QPS for float32, with both scorers sharing the resident INT8 cache. [LAION repeatability notes](https://github.com/deven96/ahnlich/pull/453)

### Recall and search breadth

A separate unfiltered Cohere 1M INT8 sweep varied `ef_search` while holding the request at top 100. Increasing search breadth from 100 to 200 took recall from 87.06% to 93.97% and throughput from 2,545 to 1,976 QPS. Each row is one timed phase. The 175 phase had a slow window, so its throughput was lower than the 200 phase.

| `ef_search` | QPS | Recall@100 | p99 latency (ms) |
| ---: | ---: | ---: | ---: |
| 100 | 2,545 | 87.06% | 10.19 |
| 105 | 2,460 | 87.90% | 11.70 |
| 110 | 2,495 | 88.51% | 10.21 |
| 120 | 2,445 | 89.57% | 10.28 |
| 150 | 2,234 | 91.76% | 10.97 |
| 175 | 1,490 | 93.03% | 21.92 |
| 200 | 1,976 | 93.97% | 12.06 |

## gRPC latency and throughput

A separate Cohere 1M cosine test measured the effect of enabling `TCP_NODELAY` on float32 HNSW. It used the same restored graph and flipped the order between the two pairs. QPS improved by about 35% in both pairs. p99 dropped from about 48 ms to 11–12 ms, while median latency rose by about 1 ms. Eight sampled full responses matched in each phase. [Network change and benchmark notes](https://github.com/deven96/ahnlich/pull/450)

| Pair | QPS before → after | Median latency before → after | p99 latency before → after |
| --- | ---: | ---: | ---: |
| 1 | 1,591 → 2,143 | 6.29 → 7.23 ms | 48.60 → 11.51 ms |
| 2 | 1,590 → 2,157 | 6.18 → 7.19 ms | 48.39 → 11.41 ms |

## Cohere load and index build time

These earlier float32 tests loaded 768-dimensional Cohere vectors in batches of 100. The reported time covers loading and, for HNSW, index construction. The 1M worker comparison used the same Ahnlich build. The search-only experiments above used restored graphs and measured search separately.

| Dataset | Index | Load workers | Load duration |
| --- | --- | ---: | ---: |
| Cohere 1M | HNSW | 1 | 1 h 55 min 26 s |
| Cohere 1M | HNSW | 4 | 32 min 4 s |
| Cohere 10M | HNSW | 4 | 7 h 7 min 18 s |

The 10M load completed. The search sweep produced four complete 30-second throughput measurements before ending during the 20-client phase. These results cover the earlier float32 build.

| Concurrent clients | QPS |
| ---: | ---: |
| 12 | 1,067 |
| 14 | 1,204 |
| 16 | 1,104 |
| 18 | 1,407 |

## Reproducing the benchmarks

Reproduction instructions will be added once the Ahnlich adapter is available upstream in VectorDBBench.
