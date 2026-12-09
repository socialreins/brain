#!/usr/bin/env bash
# Sets Stripe up for SocialReins Cloud: the three plans (monthly and yearly prices), the two X credit packs and the
# webhook endpoint. Safe to run again: a price is found by its lookup key and a product by its metadata, so nothing is
# made twice. Works in test mode and live mode alike; the key decides which.
#
#   STRIPE_SECRET_KEY=sk_test_... scripts/stripe-setup.sh https://brain.socialreins.com .secret/stripe-out.env
#
# Writes the STRIPE_PRICE_* lines, and the webhook's signing secret when the endpoint is new, to the file named last
# (mode 600), and prints only the names it wrote. The key and the signing secret are never printed.
# Amounts are in US cents (decisions 0006 and 0043). Needs curl and jq.
set -euo pipefail

brain="${1:?usage: stripe-setup.sh BRAIN_URL OUT_FILE}"
out="${2:?usage: stripe-setup.sh BRAIN_URL OUT_FILE}"
: "${STRIPE_SECRET_KEY:?set STRIPE_SECRET_KEY}"
case "$STRIPE_SECRET_KEY" in sk_* | rk_*) ;; *) echo "STRIPE_SECRET_KEY is not a Stripe secret key" >&2; exit 1 ;; esac
brain="${brain%/}"
api="${STRIPE_API_URL:-https://api.stripe.com}"

stripe() { # METHOD PATH [curl form args...]
  local method="$1" path="$2"
  shift 2
  curl -sS --fail-with-body -X "$method" -u "$STRIPE_SECRET_KEY:" "$api$path" "$@"
}

# The product of a plan or pack, found by metadata[socialreins] or made.
product_of() { # KEY NAME
  local found
  found=$(stripe GET "/v1/products?active=true&limit=100" | jq -r --arg k "$1" '.data[] | select(.metadata.socialreins == $k) | .id' | head -n1)
  if [ -n "$found" ]; then echo "$found"; return; fi
  stripe POST /v1/products -d "name=$2" -d "metadata[socialreins]=$1" | jq -r .id
}

# A price found by its lookup key or made. INTERVAL is month, year or "" for a one-time price.
price_of() { # LOOKUP PRODUCT CENTS INTERVAL
  local found
  found=$(stripe GET "/v1/prices?lookup_keys[]=$1&active=true" | jq -r '.data[0].id // empty')
  if [ -n "$found" ]; then echo "$found"; return; fi
  local args=(-d "lookup_key=$1" -d "product=$2" -d "unit_amount=$3" -d currency=usd)
  [ -n "$4" ] && args+=(-d "recurring[interval]=$4")
  stripe POST /v1/prices "${args[@]}" | jq -r .id
}

umask 077
: >"$out"
emit() { printf '%s=%s\n' "$1" "$2" >>"$out"; echo "wrote $1"; }

plan() { # KEY NAME ENVNAME MONTH_CENTS YEAR_CENTS
  local product
  product=$(product_of "$1" "$2")
  emit "STRIPE_PRICE_$3" "$(price_of "socialreins_$1_month" "$product" "$4" month)"
  emit "STRIPE_PRICE_$3_YEARLY" "$(price_of "socialreins_$1_year" "$product" "$5" year)"
}
plan scheduler "SocialReins Scheduler" SCHEDULER 1900 19000
plan automation "SocialReins Scheduler and Automation" AUTOMATION 4900 49000
plan agency "SocialReins Agency" AGENCY 9900 99000

pack() { # KEY NAME ENVNAME CENTS
  emit "STRIPE_PRICE_$3" "$(price_of "socialreins_$1" "$(product_of "$1" "$2")" "$4" "")"
}
pack x100 "SocialReins X credits: 100 posts" X100 500
pack x500 "SocialReins X credits: 500 posts" X500 2000

# The webhook endpoint: its signing secret exists only in the answer that creates it.
url="$brain/webhooks/stripe"
existing=$(stripe GET "/v1/webhook_endpoints?limit=100" | jq -r --arg u "$url" '.data[] | select(.url == $u) | .id' | head -n1)
if [ -n "$existing" ]; then
  echo "webhook endpoint $url exists ($existing); its signing secret is shown only in the Stripe dashboard, so STRIPE_WEBHOOK_SECRET was not written"
else
  events=(customer.subscription.created customer.subscription.updated customer.subscription.deleted customer.subscription.trial_will_end
    checkout.session.completed checkout.session.async_payment_succeeded invoice.payment_failed charge.refunded charge.dispute.created)
  args=(-d "url=$url")
  for e in "${events[@]}"; do args+=(-d "enabled_events[]=$e"); done
  secret=$(stripe POST /v1/webhook_endpoints "${args[@]}" | jq -r .secret)
  emit STRIPE_WEBHOOK_SECRET "$secret"
fi
echo "done: put the lines of $out on Railway brain, then check GET /v1/team/billing lists agency in offers"
