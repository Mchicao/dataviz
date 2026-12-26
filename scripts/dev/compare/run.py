import runpy
import sys
from pathlib import Path

folder = Path(__file__).resolve().parent
sys.path.insert(0, str(folder))
sys.argv = sys.argv[1:]
runpy.run_path(str(folder / f"{sys.argv[0]}.py"), run_name="__main__")
