# Billing module

Holds each team to the plan it pays for, sells plans and credit packs through Stripe.

**Off by default.** While it is off nothing is limited or charged. A server for your own team leaves it off.

## Turn it on

1. Fill in the Stripe values under Admin, Settings, Billing, or set `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`
   and the `STRIPE_PRICE_*` variables (`scripts/stripe-setup.sh` makes them).
2. Switch on "Charge for plans" on the same page, or name `billing` in `MODULES`.

The routes are in `app/src/routes/` and the tables in `app/database/migrations/`, so switching the module
off and on again loses nothing.
