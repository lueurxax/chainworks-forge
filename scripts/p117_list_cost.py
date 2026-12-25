"""Check the real Human Files PostgreSQL plan as unrelated outputs grow."""
from pathlib import Path
import re
import subprocess
import tempfile

from p117_postgres import isolated_postgres

ROOT = Path(__file__).resolve().parents[1]


def main():
    with tempfile.TemporaryDirectory(prefix='p117-page-') as name, isolated_postgres(Path(name)):
        result = subprocess.run(
            [str(ROOT / 'scripts/cargo-managed'), 'test', '--offline', '--locked', '-p', 'db',
             '--test', 'human_files', 'large_publication_list_reads_only_reachable_sources',
             '--', '--exact', '--show-output'],
            cwd=ROOT / 'control-plane', stdout=subprocess.PIPE, text=True, check=True)
    print(result.stdout)
    visits = re.findall(r'^P117 full list rows=2 sources=1026 added=(\d+) postgres_visits=(\d+)$',
                        result.stdout, re.MULTILINE)
    if ([int(count) for count, _ in visits] != [0, 100, 1000]
            or len({cost for _, cost in visits}) != 1
            or int(visits[0][1]) <= 0):
        raise ValueError('incomplete or changing PostgreSQL list plan')


if __name__ == '__main__':
    main()
