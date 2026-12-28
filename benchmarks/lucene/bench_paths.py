"""Both engines can live on an executable scratch volume."""
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
from output_paths import output_directory

RELEASE = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve() / "release"
L0 = RELEASE / "examples/lucene_bench"
BUNDLE = Path(os.environ.get("LUCENE_BUNDLE", ROOT / "data/lucene-portable")).resolve()
