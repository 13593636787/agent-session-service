"""Pinned upstream LoCoMo formulas, plus explicitly non-official LME proxies."""
import ast
from collections import Counter
import contextlib
import io
import math
import re
import random
import string


def load_locomo(path):
    # Compile the exact upstream function nodes needed for F1. Avoid unrelated
    # bert_score/torch imports; no upstream scoring expressions are rewritten.
    import regex
    import numpy
    from nltk.stem import PorterStemmer
    names = {"normalize_answer", "f1_score", "f1", "eval_question_answering"}
    tree = ast.parse(path.read_text())
    nodes = [n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name in names]
    if {n.name for n in nodes} != names:
        raise RuntimeError("upstream_metric_contract_changed")
    namespace = {"regex": regex, "np": numpy, "string": string, "Counter": Counter,
                 "ps": PorterStemmer()}
    exec(compile(ast.Module(body=nodes, type_ignores=[]), str(path), "exec"), namespace)
    return namespace


def locomo_score(metric, question, prediction):
    row = {"answer": question["answer"], "category": question["category"],
           "evidence": question.get("evidence", []), "prediction": prediction}
    with contextlib.redirect_stdout(io.StringIO()):
        values, _, _ = metric["eval_question_answering"]([row])
    # Upstream's missing-context recall=1 is NOT a measured evidence recall.
    return float(values[0])


def lexical_proxy(prediction, gold):
    def normalize(text):
        return re.findall(r"\w+", str(text).casefold())
    a, b = normalize(prediction), normalize(gold)
    overlap = sum((Counter(a) & Counter(b)).values())
    return {"token_f1_proxy": 2 * overlap / (len(a) + len(b)) if a or b else 1.0,
            "exact_match_proxy": float(a == b)}


def paired_cluster_interval(rows, left="service", right="bm25", repetitions=2000):
    """Paired QA delta; bootstrap whole histories, never individual LoCoMo QAs."""
    pairs = {}
    for row in rows:
        if row["track"] in (left, right):
            pairs.setdefault((row["sample_id"], row["question_id"]), {})[row["track"]] = row
    groups = {}
    for (sample, _), pair in pairs.items():
        if left not in pair or right not in pair:
            continue
        field = "upstream_locomo_score" if pair[left]["dataset"] == "locomo" else "token_f1_proxy"
        groups.setdefault(sample, []).append(pair[left].get(field, 0) - pair[right].get(field, 0))
    if not groups:
        return {"paired_questions": 0, "independent_histories": 0, "ci95": None}
    values = list(groups.values())
    total = sum(map(len, values))
    result = {"paired_questions": total, "independent_histories": len(values),
              "mean_delta": sum(map(sum, values))/total, "ci95": None}
    if len(values) < 2:
        result["ci_unavailable_reason"] = "fewer_than_two_independent_histories"
        return result
    rng, draws = random.Random(20261127), []
    for _ in range(repetitions):
        sampled = [rng.choice(values) for _ in values]
        draws.append(sum(map(sum, sampled))/sum(map(len, sampled)))
    draws.sort()
    result["ci95"] = [draws[int(.025*(len(draws)-1))], draws[int(.975*(len(draws)-1))]]
    return result


class BM25:
    """Deterministic full-history baseline, k1=1.2 b=.75, English word tokens."""
    def __init__(self, documents):
        self.documents = documents
        self.tokens = [Counter(self.tokenize(d)) for d in documents]
        self.lengths = [sum(t.values()) for t in self.tokens]
        self.avg = sum(self.lengths) / max(len(documents), 1)
        self.df = Counter(token for tokens in self.tokens for token in tokens)

    @staticmethod
    def tokenize(text):
        return re.findall(r"\w+", text.casefold())

    def retrieve_indices(self, query, limit=4096):
        scores = []
        for i, tf in enumerate(self.tokens):
            score = 0.0
            for token in set(self.tokenize(query)):
                n = tf.get(token, 0)
                if n:
                    idf = math.log(1 + (len(self.documents) - self.df[token] + .5) / (self.df[token] + .5))
                    score += idf * n * 2.2 / (n + 1.2 * (.25 + .75 * self.lengths[i] / max(self.avg, 1)))
            if score > 0:
                scores.append((-score, i))
        selected, size = [], 0
        for _, i in sorted(scores):
            document = self.documents[i]
            if size + len(document.encode()) + 1 <= limit:
                selected.append(i)
                size += len(document.encode()) + 1
        return selected

    def retrieve(self, query, limit=4096):
        return "\n".join(self.documents[i] for i in self.retrieve_indices(query, limit))
