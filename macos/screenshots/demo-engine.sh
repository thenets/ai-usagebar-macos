#!/bin/sh
# Stands in for the ai-usagebar engine when screenshots are taken: made-up
# usage in the engine's --json shape. No account, network or Keychain access.
at() { date -u "$@" +%Y-%m-%dT%H:%M:%SZ; }
case "$*" in
"--vendor anthropic --json"*)
    week=$(at -v+3d -v+4H -v+30S)
    cat <<JSON
{"vendor":"anthropic","stale":false,"cache_age_seconds":0,"snapshot":{
 "plan":"Demo","weekly":{"utilization_pct":58,"resets_at":"$week"},
 "sonnet":{"utilization_pct":21,"resets_at":"$week"},
 "weekly_breakdown":[
  {"key":"claude_code","name":"Claude Code","share_pct":69,"limit_pct":40},
  {"key":"chats","name":"Chats","share_pct":21,"limit_pct":12},
  {"key":"cowork","name":"Cowork","share_pct":10,"limit_pct":6}]}}
JSON
    ;;
"--vendor openai --json")
    cat <<JSON
{"vendor":"openai","stale":false,"cache_age_seconds":0,"snapshot":{
 "plan":"Demo","weekly":{"utilization_pct":34,"resets_at":"$(at -v+5d -v+9H -v+30S)"}}}
JSON
    ;;
*) exit 1 ;;
esac
