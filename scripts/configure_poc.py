#!/usr/bin/env python3
"""Create a new private local POC directory; never overwrite existing state."""
import argparse
import json
import os
from pathlib import Path
from evaluate_live import service_config


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--directory', type=Path, required=True)
    parser.add_argument('--model-ready', type=Path, required=True)
    args = parser.parse_args()
    directory = args.directory.absolute()
    model = json.loads(args.model_ready.read_text())
    for key in ('socket_path', 'endpoint', 'model'):
        if not isinstance(model.get(key), str) or not model[key]:
            raise SystemExit('missing model field: ' + key)
    if not Path(model['socket_path']).is_absolute():
        raise SystemExit('model socket must be absolute')
    if len(str(directory / 'master-agent.sock').encode()) > 100:
        raise SystemExit('directory path too long for service socket')
    os.umask(0o077)
    directory.mkdir(mode=0o700, parents=False, exist_ok=False)
    config = directory / 'service.toml'
    config.write_text(service_config(directory, model).replace('workers = 2', 'workers = 1'))
    print(config)


if __name__ == '__main__':
    main()
