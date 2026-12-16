import pytest

from codex_token_report.credit_rate_parser import parse_credit_rates

DOCUMENT = """
## Speed multipliers
| Model | Included usage | Credits / PAYG |
| --- | --- | --- |
| GPT-6.3 Astra | 2x | 2x |
## Token rates
<table>
  <thead>
    <tr><th scope="col">Credits per 1M tokens</th>
        <th>Input Tokens</th><th>Cached input tokens</th><th>Output Tokens</th></tr>
  </thead>
  <tbody>
    <tr><td>GPT-6.3 Astra</td><td style="text-align:center">200 credits</td>
        <td>10 credits</td><td>1,000 credits</td></tr>
    <tr><td>Future&nbsp;Model *</td><td>2.5 credits</td>
        <td>0.25 credits</td><td>12.5 credits</td></tr>
    <tr><td>GPT-Image-2 (text)</td><td>125 credits</td>
        <td>31.25 credits</td><td>250 credits</td></tr>
    <tr><td>GPT-Image-2 (image)</td><td>200 credits</td>
        <td>50 credits</td><td>750 credits</td></tr>
  </tbody>
  <tfoot><tr><td colspan="4">Notes about USD pricing</td></tr></tfoot>
</table>
## Other rates
<table><tr><td>Unrelated</td></tr></table>
"""


def test_token_rates_only_include_text_models_in_the_correct_section():
    assert parse_credit_rates(DOCUMENT) == {
        "gpt-6.3-astra": (200, 10, 1000),
        "future-model": (2.5, 0.25, 12.5),
    }


def test_token_rates_also_support_markdown_tables():
    document = """
## Token rates
| Credits per 1M tokens | Input tokens | Cached input tokens | Output tokens |
| --- | :---: | :---: | :---: |
| GPT‑7 Beta | 10 credits | 1 credit | 1,234.5 credits |
"""
    assert parse_credit_rates(document.replace("\n", "\r\n")) == {"gpt-7-beta": (10, 1, 1234.5)}


@pytest.mark.parametrize(("old", "new"), [
    ("## Token rates", "## Other costs"),
    ("Credits per 1M tokens", "Credits per 1K tokens"),
    ("Cached input tokens", "Output Tokens"),
    ("<td>10 credits</td>", ""),
    ("1,000 credits", "10,00 credits"),
    ("1,000 credits", "$1,000"),
    ("1,000 credits", "1,000"),
    ("1,000 credits", "NaN credits"),
    ("1,000 credits", "0 credits"),
    ("1,000 credits", "-12 credits"),
    ("1,000 credits", "9" * 320 + " credits"),
    ("Future&nbsp;Model *", "gpt-6.3-astra"),
    ("</table>", ""),
])
def test_bad_or_partial_tables_fail_without_returning_a_partial_catalog(old, new):
    with pytest.raises(ValueError):
        parse_credit_rates(DOCUMENT.replace(old, new))
