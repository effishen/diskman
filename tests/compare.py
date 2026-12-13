#!/usr/bin/env python3
import json, sys
a = json.load(open(sys.argv[1])); b = json.load(open(sys.argv[2]))
ign = {'mtime'}
bad = 0
for k in sorted(set(a['entries']) | set(b['entries'])):
    x, y = a['entries'].get(k), b['entries'].get(k)
    if x is None or y is None:
        print('only in', 'dst' if x is None else 'src', k); bad += 1; continue
    # directory mtimes/nlink of /etc may change when rc.local is added
    dx = {kk: v for kk, v in x.items() if kk not in ign}
    dy = {kk: v for kk, v in y.items() if kk not in ign}
    if k in ('etc', '.'):
        dx.pop('nlink', None); dy.pop('nlink', None)
    bx, by = dx.pop('blocks', 0), dy.pop('blocks', 0)
    if abs(bx - by) > 16 + bx // 100:
        print('BLOCKS', k, bx, by); bad += 1
    if dx != dy:
        print('DIFF', k, dx, dy); bad += 1
if a['hardlinks'] != b['hardlinks']:
    print('hardlink groups differ'); bad += 1
print('entries:', len(a['entries']), 'differences:', bad)
sys.exit(1 if bad else 0)
