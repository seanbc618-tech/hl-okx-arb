"""Venue plugins for same-underlying hedges.

A venue describes public taker cost, quote currency, and settlement clock.
It does not place orders. Strategies still speak ``Intent`` only.
"""
from paper.venues.costs import pair_cost
from paper.venues.registry import get_venue, list_venues

__all__ = ["get_venue", "list_venues", "pair_cost"]
