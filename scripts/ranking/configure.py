"""Write the validated operating points used by the engine and browser demo."""
import argparse
from pathlib import Path

from common import read, write


def configure(root):
    settings = {
        "lexical": read(root / "lexical.json")["configs"]["lexical"],
        "quorum_margin": read(root / "quorum-report.json")["points"]["gate_budget"]["quorum_margin"],
        "blend": read(root / "blend.json")["weight"],
    }
    write(root / "bundle" / "config.json", settings)
    print(settings)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    configure(parser.parse_args().root)
