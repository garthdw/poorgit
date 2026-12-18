#!/usr/bin/env bash
# Lists every setting lazygit has, from the fork's config schema, so that poorgit-config warns
# only about settings lazygit lacks too, and poorgit's schema lists the rest as deprecated. Rerun
# after updating the fork, then `just docs-schema`.
set -euo pipefail

lazygit="${LAZYGIT:?set it to a checkout of github.com/garthdw/lazygit}"
output="$(cd "$(dirname "$0")/.." && pwd)/crates/poorgit-config/src/lazygit_settings.txt"

# The items of a list are listed under `*`, which poorgit-config writes for their index. A type
# that holds a list of itself, such as a custom command menu, is listed once.
jq -r '
  . as $root
  | def setting_paths($prefix; $seen):
      if has("$ref") then
        (."$ref" | sub("^#/\\$defs/"; "")) as $name
        | if ($seen | index($name)) then empty
          else $root["$defs"][$name] | setting_paths($prefix; $seen + [$name]) end
      elif .type == "array" and .items then .items | setting_paths($prefix + "*."; $seen)
      else (.properties // {}) | to_entries[]
        | ($prefix + .key) as $path | $path, (.value | setting_paths($path + "."; $seen))
      end;
  setting_paths(""; [])
' "$lazygit/schema-master/config.json" | LC_ALL=C sort -u >"$output"
