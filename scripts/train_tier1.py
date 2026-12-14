"""Rebuild the small synthetic English baseline with numpy and onnx. No user data.

Twenty disjoint sender/layout groups per class and extension. Class vocabulary
is shared, but senders, ordering and reference numbers are group-specific.
A fifth of examples are intentionally ambiguous (two competing topics).
"""
import hashlib
import json
from pathlib import Path
import random
import numpy as np
from onnx import helper, numpy_helper, TensorProto, checker

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "crates/filesmate-core/src/classify/tier1"
OUT.mkdir(parents=True, exist_ok=True)
TOPICS = {
    "invoice": "invoice billing due payable remittance subtotal",
    "receipt": "receipt purchased cashier paid change total",
    "bank_statement": "bank deposit debit balance withdrawal statement",
    "tax_document": "tax taxpayer withholding deduction taxable refund",
    "contract": "contract agreement parties hereby obligations clause",
    "id_document": "passport nationality identity surname citizenship expiry",
    "ticket": "flight boarding ticket seat departure passenger",
    "resume": "resume experience skills education employment curriculum",
    "study_material": "lecture chapter study lesson syllabus notes",
    "document": "document report memo proposal minutes review",
    "screenshot": "screenshot capture snipping desktop window display",
    "photo": "photograph camera portrait exposure aperture photo",
    "graphic": "graphic illustration artwork logo vector design",
    "spreadsheet": "spreadsheet workbook cells formula worksheet rows",
    "presentation": "presentation slides keynote slideshow deck speaker",
    "ebook": "ebook publisher isbn author novel edition",
    "installer": "installer setup install wizard executable package",
    "archive": "archive compressed zip backup tar compression",
    "audio": "audio music track recording podcast song",
    "video": "video movie film footage clip duration",
    "code": "function import return class const def",
    "other": "miscellaneous unknown unsorted miscellaneous uncategorized random",
}
rng = random.Random(42)
labels = list(TOPICS)
sensitive = [2, 3, 4, 5]


def bucket(token):
    value = 2166136261
    for b in token.encode():
        value = ((value ^ b) * 16777619) & 0xffffffff
    return value % 3072


def examples():
    for group in range(20):
        for y, topic in enumerate(TOPICS.values()):
            for i in range(10):
                words = rng.sample(topic.split(), 4)
                if i % 5 == 0:
                    competitor = labels[(y + rng.randrange(1, len(labels))) % len(labels)]
                    words[2:] = rng.sample(TOPICS[competitor].split(), 2)
                words += [f"sender{group}", str(rng.randrange(100000))]
                rng.shuffle(words)
                text = " ".join(words)
                row = dict(sampleId=f"{group}-{y}-{i}", corpusSource="filesmate-synthetic-v1",
                           trueCategory=labels[y], languageIso="en", extension="txt",
                           mimeType="text/plain", isScanned=False, originDomainBucket="none",
                           vendorTemplateGroupId=str(group), isSynthetic=True,
                           extractedTextSha256=hashlib.sha256(text.encode()).hexdigest())
                yield row, words, y


def export(name, x, y, w, b, activation=False):
    nodes = [helper.make_node("Gemm", [x, "w", "b"], ["raw" if activation else y])]
    if activation:
        nodes.append(helper.make_node("Sigmoid", ["raw"], [y]))
    def info(n, d):
        return helper.make_tensor_value_info(n, TensorProto.FLOAT, [1, d])
    graph = helper.make_graph(nodes, name, [info(x, w.shape[0])], [info(y, w.shape[1])],
                              [numpy_helper.from_array(w.astype("float32"), "w"),
                               numpy_helper.from_array(b.astype("float32"), "b")])
    model = helper.make_model(graph, opset_imports=[helper.make_opsetid("", 17)], ir_version=9)
    checker.check_model(model)
    raw = model.SerializeToString()
    (OUT / name).write_bytes(raw)
    return hashlib.sha256(raw).hexdigest()


rows = list(examples())
corpus = ROOT / "target/tier1.jsonl"
corpus.parent.mkdir(exist_ok=True)
corpus.write_text("".join(json.dumps(r) + "\n" for r, _, _ in rows))
train, cal, test = rows[:3080], rows[3080:3740], rows[3740:]
# Capped, class-conditional word frequencies with shared background removed.
counts = np.zeros((4096, 22))
for _, words, label in train:
    for word in set(words):
        counts[bucket("word:" + word), label] += 1
w = np.clip((counts - counts.mean(axis=1, keepdims=True) - 12) / 24, 0, 3)


def evaluate(split):
    z = np.stack([sum(w[bucket("word:" + s)] for s in set(words)) for _, words, _ in split])
    p = np.exp(z - z.max(axis=1, keepdims=True))
    p /= p.sum(axis=1, keepdims=True)
    top = np.sort(p)[:, ::-1]
    pred = z.argmax(axis=1)
    truth = np.array([y for _, _, y in split])
    x = np.zeros((len(split), 40))
    x[:, 0], x[:, 1] = top[:, 0], top[:, 1]
    x[:, 2] = top[:, 0] - top[:, 1]
    x[:, 3] = -(p * np.log(p)).sum(axis=1) / np.log(22)
    x[:, 4], x[:, 5] = z.max(axis=1), top[:, :3].sum(axis=1)
    return x, pred, pred == truth


def sigmoid(x):
    return 1 / (1 + np.exp(-x))


# Logistic calibration on the independent calibration split. Signals absent
# from this corpus keep zero coefficients until representative data exists.
x, _, correct = evaluate(cal)
coef, bias = np.zeros(40), 0.
for _ in range(4000):
    err = sigmoid(x @ coef + bias) - correct
    coef -= 0.05 * (x.T @ err / len(x) + 0.0001 * coef)
    bias -= 0.05 * err.mean()
x, pred, correct = evaluate(test)
prob = sigmoid(x @ coef + bias)
bins = np.minimum(14, (prob * 15).astype(int))
ece = sum(abs((prob - correct)[bins == i].sum()) for i in range(15)) / len(prob)
precision = correct[prob >= .85].mean()
private = correct[(prob >= .92) & np.isin(pred, sensitive)].mean()
if not (ece <= .05 and precision >= .97 and private >= .99):
    raise SystemExit(f"Failed synthetic gate {ece=} {precision=} {private=}")
manifest = dict(datasetVersion="filesmate-synthetic-v1", classes=labels, temperature=1.,
                calibrationSplitSize=len(cal), heldOutTestSize=len(test), heldOutEce=ece,
                precisionAt085=precision, sensitivePrecisionAt092=private,
                classifierSha256=export("doc_classifier_v1.onnx", "features", "logits", w, np.zeros(22)),
                calibratorSha256=export("confidence_calibrator_v1.onnx", "cal_features",
                                        "calibrated_prob", coef[:, None], np.array([bias]), True))
(OUT / "tier1_manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
print(manifest)
