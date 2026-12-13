"""Write the validated operating points used by the engine and browser demo."""
import argparse
from pathlib import Path

from common import read, write


def configure(root):
    points = read(root / "quorum-report.json")["points"]
    settings = {
        "lexical": read(root / "lexical.json")["configs"]["lexical"],
        "quorum_margin": points["gate_budget"]["quorum_margin"],
        "recall_margin": points["gate_recall"]["quorum_margin"],
        "blend": read(root / "blend.json")["weight"],
    }
    write(root / "bundle" / "config.json", settings)
    print(settings)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    configure(parser.parse_args().root)
