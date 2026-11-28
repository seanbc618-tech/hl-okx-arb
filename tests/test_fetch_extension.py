"""Extension caches may not replace BTC/ETH, FX, or an existing file."""
from pathlib import Path

import pytest

from paper.venues.fetch_extension import assert_extension_cache_path, symbol_for


def test_extension_refuses_existing_xvenue_names(tmp_path: Path):
    with pytest.raises(RuntimeError, match="existing xvenue"):
        assert_extension_cache_path(Path("backtest/data/xvenue/btc_okx.json"))
    with pytest.raises(RuntimeError, match="existing xvenue"):
        assert_extension_cache_path(Path("backtest/data/xvenue/eth_hl.json"))
    with pytest.raises(RuntimeError, match="existing xvenue"):
        assert_extension_cache_path(Path("backtest/data/xvenue/fx_usdtusd.json"))
    with pytest.raises(RuntimeError, match="existing xvenue"):
        assert_extension_cache_path(Path("backtest/data/xvenue/manifest.json"))
    with pytest.raises(RuntimeError, match="locked or legacy"):
        assert_extension_cache_path(Path("backtest/data/xvenue/sol_30d.json"))
    with pytest.raises(RuntimeError, match="xvenue"):
        assert_extension_cache_path(Path("backtest/data/sol_okx.json"))
    ok = tmp_path / "xvenue" / "sol_okx.json"
    assert_extension_cache_path(ok)


def test_extension_symbols_are_not_btc_eth_caches():
    assert symbol_for("SOL", "okx") == "SOL-USDT-SWAP"
    assert symbol_for("SOL", "kraken") == "PF_SOLUSD"
    assert symbol_for("SOL", "dydx") == "SOL-USD"
    with pytest.raises(RuntimeError):
        symbol_for("BTC", "kraken")
