"""The data releases the generators read, so a generator run again writes the same tables.

Each cache is named after its release, so a release changed here is fetched afresh.
"""

UNICODE = "17.0.0"
# CLDR's JSON and npm packages name a release `49.0.0`, its repository `release-49`.
CLDR = "49.0.0"
CLDR_TAG = "release-49"
ICU_TAG = "release-79.1"
TZDATA = "2026f"

UCD = f"https://www.unicode.org/Public/{UNICODE}/ucd/"
EMOJI = f"https://www.unicode.org/Public/{UNICODE}/emoji/"
UCA = f"https://www.unicode.org/Public/{UNICODE}/uca/allkeys.txt"
CLDR_JSON = f"https://raw.githubusercontent.com/unicode-org/cldr-json/{CLDR}/cldr-json/"
CLDR_REPO = f"https://raw.githubusercontent.com/unicode-org/cldr/{CLDR_TAG}/common/"
ICU_REPO = f"https://raw.githubusercontent.com/unicode-org/icu/{ICU_TAG}/icu4c/source/"
TZDATA_ARCHIVE = f"https://data.iana.org/time-zones/releases/tzdata{TZDATA}.tar.gz"

UCD_CACHE = f".ucd-{UNICODE}"
UCA_CACHE = f".allkeys-{UNICODE}.txt"
CLDR_CACHE = f".cldr-{CLDR}"
ICU_CACHE = f".icu-{ICU_TAG}"
TZDATA_CACHE = f".tzdata-{TZDATA}"
