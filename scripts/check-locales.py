#!/usr/bin/env python3
"""Garante paridade entre crates/ui/locales/en.toml e pt-BR.toml.

Falha (exit 1) se o conjunto de chaves achatadas ou o conjunto de
placeholders {..} de qualquer chave divergir entre os locales.
Uso local: python3 scripts/check-locales.py
"""
import pathlib, re, sys, tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
LOCALES = ROOT / "crates" / "ui" / "locales"

def flatten(d, prefix=""):
    out = {}
    for key, value in d.items():
        flat_key = f"{prefix}.{key}" if prefix else key
        if isinstance(value, dict):
            out.update(flatten(value, flat_key))
        else:
            out[flat_key] = value
    return out

def placeholders(s):
    return set(re.findall(r"\{([^{}]+)\}", str(s)))

def main():
    en = flatten(tomllib.loads((LOCALES / "en.toml").read_text(encoding="utf-8")))
    pt = flatten(tomllib.loads((LOCALES / "pt-BR.toml").read_text(encoding="utf-8")))
    errors = []
    for key in sorted(set(en) - set(pt)):
        errors.append(f"chave só em en.toml: {key}")
    for key in sorted(set(pt) - set(en)):
        errors.append(f"chave só em pt-BR.toml: {key}")
    for key in sorted(set(en) & set(pt)):
        if placeholders(en[key]) != placeholders(pt[key]):
            errors.append(f"placeholders divergem em {key}: en={sorted(placeholders(en[key]))} pt={sorted(placeholders(pt[key]))}")
        if not str(en[key]).strip() or not str(pt[key]).strip():
            errors.append(f"valor vazio em {key}")
    if errors:
        print("\n".join(errors))
        return 1
    print(f"locales OK: {len(en)} chaves em paridade (en × pt-BR)")
    return 0

if __name__ == "__main__":
    sys.exit(main())
