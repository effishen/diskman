#!/usr/bin/env python3
# Deterministic manifest of a mounted filesystem tree (for before/after comparison).
import hashlib, json, os, stat, sys

def manifest(root, skip=()):
    out = {}
    inode_paths = {}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        for name in sorted(dirnames + filenames) + ([] if dirpath != root else ['.']):
            p = os.path.join(dirpath, name) if name != '.' else root
            rel = os.path.relpath(p, root)
            if rel in skip:
                continue
            st = os.lstat(p)
            e = {'mode': oct(st.st_mode), 'uid': st.st_uid, 'gid': st.st_gid, 'nlink': st.st_nlink,
                 'mtime': st.st_mtime_ns}
            if stat.S_ISREG(st.st_mode):
                h = hashlib.sha256()
                with open(p, 'rb') as f:
                    for chunk in iter(lambda: f.read(1 << 20), b''):
                        h.update(chunk)
                e['size'] = st.st_size
                e['sha'] = h.hexdigest()
                e['blocks'] = st.st_blocks
            elif stat.S_ISLNK(st.st_mode):
                e['target'] = os.readlink(p)
            elif stat.S_ISCHR(st.st_mode) or stat.S_ISBLK(st.st_mode):
                e['rdev'] = st.st_rdev
            try:
                xs = {}
                for k in sorted(os.listxattr(p, follow_symlinks=False)):
                    xs[k] = os.getxattr(p, k, follow_symlinks=False).hex()
                if xs:
                    e['xattr'] = xs
            except OSError:
                pass
            inode_paths.setdefault(st.st_ino, []).append(rel)
            out[rel] = e
    links = sorted(sorted(v) for v in inode_paths.values() if len(v) > 1)
    return {'entries': out, 'hardlinks': links}

if __name__ == '__main__':
    skip = set(sys.argv[3:]) if len(sys.argv) > 3 else set()
    json.dump(manifest(sys.argv[1], skip), open(sys.argv[2], 'w'), indent=0, sort_keys=True)
