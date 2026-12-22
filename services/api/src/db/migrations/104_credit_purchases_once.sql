-- The description of a purchase is the id of Stripe's checkout session. Stripe
-- can tell about a session more than once, but it counts once.
CREATE UNIQUE INDEX IF NOT EXISTS idx_credit_transactions_purchase
  ON credit_transactions (description) WHERE type = 'top_up';
