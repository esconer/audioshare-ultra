#!/usr/bin/env bash
set -euo pipefail

# Companion bridge polling AudioShare's localhost lip-sync endpoint and
# updating VLC's local HTTP interface audio delay (/requests/status.xml).
# Resets VLC audio delay to 0 on exit.

AUDIOSHARE_LIPSYNC_URL="${AUDIOSHARE_LIPSYNC_URL:-http://127.0.0.1:19847/v1/lipsync}"
VLC_HTTP_URL="${VLC_HTTP_URL:-http://127.0.0.1:8080}"
VLC_HTTP_PASSWORD="${VLC_HTTP_PASSWORD:-}"
POLL_INTERVAL_S="${POLL_INTERVAL_S:-0.5}"

last_delay_ms="unset"

ms_to_seconds() {
  local ms="$1"
  local sign=""
  if [[ "$ms" -lt 0 ]]; then
    sign="-"
    ms=$(( -ms ))
  fi
  local whole=$(( ms / 1000 ))
  local frac=$(( ms % 1000 ))
  printf "%s%d.%03d" "$sign" "$whole" "$frac"
}

set_vlc_delay_ms() {
  local delay_ms="$1"
  if [[ "$delay_ms" == "$last_delay_ms" ]]; then
    return 0
  fi
  local val
  val="$(ms_to_seconds "$delay_ms")"
  if [[ -n "$VLC_HTTP_PASSWORD" ]]; then
    if [[ "$VLC_HTTP_PASSWORD" == *$'\n'* || "$VLC_HTTP_PASSWORD" == *$'\r'* ]]; then
      echo "error: VLC_HTTP_PASSWORD must not contain newline or carriage return characters" >&2
      return 1
    fi
    local escaped_pw
    escaped_pw="${VLC_HTTP_PASSWORD//\\/\\\\}"
    escaped_pw="${escaped_pw//\"/\\\"}"
    if printf 'user = ":%s"\n' "$escaped_pw" | curl -fsS --max-time 0.3 -K - \
      "${VLC_HTTP_URL}/requests/status.xml?command=audiodelay&val=${val}" >/dev/null 2>&1; then
      last_delay_ms="$delay_ms"
    fi
  else
    if curl -fsS --max-time 0.3 \
      "${VLC_HTTP_URL}/requests/status.xml?command=audiodelay&val=${val}" >/dev/null 2>&1; then
      last_delay_ms="$delay_ms"
    fi
  fi
}

cleaned_up=0
cleanup() {
  if [[ "$cleaned_up" -eq 1 ]]; then
    return 0
  fi
  cleaned_up=1
  if [[ "$last_delay_ms" != "0" ]]; then
    set_vlc_delay_ms 0 || true
  fi
}

trap cleanup EXIT
trap 'cleanup; exit 130' INT
trap 'cleanup; exit 143' TERM

while true; do
  if body="$(curl -fsS --max-time 0.3 "${AUDIOSHARE_LIPSYNC_URL}" 2>/dev/null)"; then
    if [[ "$body" == *'"streaming":true'* ]]; then
      delay_ms="$(printf '%s' "$body" | sed -n 's/.*"recommended_audio_delay_ms":\(-\{0,1\}[0-9][0-9]*\).*/\1/p')"
      if [[ -n "$delay_ms" ]]; then
        set_vlc_delay_ms "$delay_ms"
      else
        set_vlc_delay_ms 0
      fi
    else
      set_vlc_delay_ms 0
    fi
  else
    set_vlc_delay_ms 0
  fi
  sleep "$POLL_INTERVAL_S"
done
