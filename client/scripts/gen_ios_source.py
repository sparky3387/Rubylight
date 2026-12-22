#!/usr/bin/env python3
"""Build a single-app AltStore Classic source from the verified Nightjar device IPA."""

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import plistlib
import re
import zipfile


def build_source(ipa: Path, version: str, repository: str, date: str) -> dict:
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("the iOS source only lists stable releases")
    if ipa.name != f"nightjar-ios-{version}-arm64.ipa":
        raise ValueError("IPA name does not match the release")
    with zipfile.ZipFile(ipa) as archive:
        plist = "Payload/Nightjar.app/Info.plist"
        entries = archive.namelist()
        bundles = {p.split("/")[1] for p in entries if p.startswith("Payload/") and p.split("/")[1].endswith(".app")}
        if (bundles != {"Nightjar.app"} or entries.count(plist) != 1
                or any(".appex/" in p for p in entries)):
            raise ValueError("expected one Nightjar app without extensions")
        info = plistlib.loads(archive.read(plist))
    if (info.get("CFBundleIdentifier") != "io.github.ramazankara.nightjar.ios"
            or info.get("CFBundleSupportedPlatforms") != ["iPhoneOS"]
            or info.get("CFBundleShortVersionString") != version):
        raise ValueError("Nightjar device bundle does not match the release")
    privacy = {k: v for k, v in info.items() if k.endswith("UsageDescription")}
    required = {"NSLocalNetworkUsageDescription", "NSMicrophoneUsageDescription", "NSCameraUsageDescription"}
    if not required.issubset(privacy) or not all(isinstance(v, str) and v.strip() for v in privacy.values()):
        raise ValueError("missing iOS privacy descriptions")
    for key in ("CFBundleVersion", "MinimumOSVersion"):
        if not isinstance(info.get(key), str) or not re.fullmatch(r"[0-9]+(?:\.[0-9]+){0,2}", info[key]):
            raise ValueError(f"invalid {key}")

    project = f"https://github.com/{repository}"
    release = {
        "version": version,
        "buildVersion": info["CFBundleVersion"],
        "date": date,
        "downloadURL": f"{project}/releases/download/v{version}/{ipa.name}",
        "size": ipa.stat().st_size,
        "minOSVersion": info["MinimumOSVersion"],
    }
    app = {
        "name": "Nightjar",
        "bundleIdentifier": info["CFBundleIdentifier"],
        "developerName": "Ramazan Kara",
        "localizedDescription": "Stream PC games and your desktop to your iPhone or iPad from a Moonlight-compatible host.",
        "iconURL": f"https://raw.githubusercontent.com/{repository}/v{version}/protocol/desktop/packaging/icons/ios/1024.png",
        "versions": [release],
        # package-ios.py signs ad hoc with no additional entitlements.
        "appPermissions": {"entitlements": [], "privacy": privacy},
        # Older source readers look for the current version directly on the app.
        "version": version,
        "versionDate": date,
        "downloadURL": release["downloadURL"],
        "size": release["size"],
    }
    return {
        "name": "Nightjar",
        "identifier": "io.github.ramazankara.nightjar.source",
        "sourceURL": f"{project}/releases/latest/download/nightjar-source.json",
        "website": project,
        "apps": [app],
        "news": [],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ipa", type=Path, required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--repository", required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    source = build_source(args.ipa, args.version, args.repository, datetime.now(timezone.utc).date().isoformat())
    args.out.write_text(json.dumps(source, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
