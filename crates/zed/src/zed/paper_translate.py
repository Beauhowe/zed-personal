"""One offline translation request per process, with JSON over stdin and stdout."""

import json
import os
from pathlib import Path
import re
import sys


MAX_PAGE = 24_000
MAX_BYTES = 384 * 1024
MAX_TOKENS = 160
ABBREVIATION = re.compile(
    r"(?:^|[\s(])(?:figs?|eqs?|refs?|sec|tab|vol|no|dr|prof|vs|cf|e\.g|i\.e|et al"
    r"|[a-z](?:\.[a-z])*)\.$|^(?:fig(?:ure)?|table|tab|section|eq(?:uation)?)\.? \d+\.$",
    re.IGNORECASE,
)


def paragraphs(data):
    if len(data) > MAX_BYTES:
        raise ValueError()
    values = json.loads(data.decode("utf-8"))
    if (not isinstance(values, list) or not all(isinstance(value, str) for value in values)
            or sum(map(len, values)) > MAX_PAGE):
        raise ValueError()
    return values


def sentences(paragraph):
    text = " ".join(paragraph.split())
    start = 0
    for space in re.finditer(r"(?<=[.!?]) ", text):
        sentence = text[start:space.start()]
        if not ABBREVIATION.search(sentence):
            yield sentence
            start = space.end()
    if start < len(text):
        yield text[start:]


def chunks(text, tokenizer):
    tokens = tokenizer.encode(text, out_type=str)
    if len(tokens) <= MAX_TOKENS:
        yield text, tokens
        return
    # Keep words together when possible. Long tables and strings without
    # spaces must still fit the model without silently truncating the input.
    middle = len(text) // 2
    split = text.rfind(" ", len(text) // 4, middle + 1)
    if split < 1:
        split = middle
    if not split:
        raise ValueError()
    yield from chunks(text[:split], tokenizer)
    yield from chunks(text[split:].lstrip(), tokenizer)


def translate(values, tokenizer, translator):
    groups = []
    pending = {}
    for paragraph in values:
        group = []
        for sentence in sentences(paragraph):
            if (not re.search(r"[a-zA-Z]{2}", sentence)
                    or re.fullmatch(r"(?:https?://|www\.)\S+", sentence, re.IGNORECASE)):
                group.append(sentence)
                continue
            # All-caps section headings often produce acronym expansions.
            # Keep short abbreviations such as GPU and LLM unchanged.
            if sentence.isupper() and re.fullmatch(r"[A-Z ]{5,96}", sentence):
                sentence = " ".join((word.lower() if len(word) > 4 else word)
                                    for word in sentence.split())
                sentence = sentence[0].upper() + sentence[1:]
            for fragment, tokens in chunks(sentence, tokenizer):
                group.append(fragment)
                if tokens:
                    pending[fragment] = tokens
        groups.append(group)
    translated = {}
    if pending:
        results = translator.translate_batch(
            list(pending.values()), max_batch_size=16, beam_size=4,
            max_input_length=0, max_decoding_length=384, no_repeat_ngram_size=5,
        )
        for fragment, result in zip(pending, results, strict=True):
            # The shipped tokenizer is for English. Decoding Chinese through it
            # leaves SentencePiece boundaries visible on target-only tokens.
            text = "".join(result.hypotheses[0]).replace("▁", " ").strip()
            translated[fragment] = text or fragment
    return [" ".join(translated.get(part, part) for part in group) for group in groups]


def run(root):
    values = paragraphs(sys.stdin.buffer.read(MAX_BYTES + 1))
    os.environ["OPENBLAS_NUM_THREADS"] = "1"
    from ctranslate2 import Translator
    from sentencepiece import SentencePieceProcessor

    tokenizer = SentencePieceProcessor(model_file=str(root / "sentencepiece.model"))
    translator = Translator(str(root / "model"), device="cpu", compute_type="int8", intra_threads=4)
    return translate(values, tokenizer, translator)


if __name__ == "__main__":
    # Native model diagnostics must not leak document contents or corrupt JSON.
    with os.fdopen(os.dup(1), "wb") as output, os.fdopen(os.dup(2), "wb") as errors:
        with open(os.devnull, "wb") as muted:
            os.dup2(muted.fileno(), 1)
            os.dup2(muted.fileno(), 2)
        try:
            result = run(Path(sys.argv[1]))
            output.write(json.dumps(result, ensure_ascii=False).encode("utf-8"))
        except Exception:
            errors.write("本地英译中失败，请检查模型安装和页面内容。\n".encode())
            sys.exit(1)
