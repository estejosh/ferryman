#!/bin/sh
# build_request.sh INBOX_JSON > install.sh   - one self-contained root script for `steward-ctl ask`.
# INBOX_JSON: {"project":"ferryman","master":"<name>","keys":{"<signer>":"<public key hex>",...}}
here=$(dirname "$0")
cat <<'HEAD'
# Adds the Ferryman inbox to steward. The old chat's buttons stay. Puts everything back if the
# approval pages do not come up again.
S=/opt/steward
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
python3 -I -c 'import cryptography'
HEAD
for f in inbox.py patch.py; do
  printf "cat > \"\$W/%s\" <<'END_OF_FILE'\n" "$f"
  cat "$here/$f"
  printf 'END_OF_FILE\n'
done
printf "cat > \"\$W/inbox.json\" <<'END_OF_FILE'\n"
cat "$1"
printf '\nEND_OF_FILE\n'
cat <<'TAIL'
python3 -I -c 'import json,sys; json.load(open(sys.argv[1]))["keys"]' "$W/inbox.json"
python3 -I "$W/patch.py" "$S/steward.py" "$W/steward.py"
cp -p "$S/steward.py" "$S/steward.py.pre-inbox"
back() {
  cp -p "$S/steward.py.pre-inbox" "$S/steward.py"
  rm -f "$S/inbox.py" /etc/steward/inbox.json
  systemctl restart steward-web || true
  echo "PUT BACK: the inbox was not added"
}
install -m 644 "$W/inbox.py" "$S/inbox.py"
install -m 600 "$W/inbox.json" /etc/steward/inbox.json
install -m 644 "$W/steward.py" "$S/steward.py"
if ! { python3 -I "$S/steward.py" ctl inbox >/dev/null && systemctl restart steward-web \
       && sleep 5 && systemctl is-active --quiet steward-web; }; then
  back
  exit 1
fi
echo "inbox added; approval pages running"
TAIL
