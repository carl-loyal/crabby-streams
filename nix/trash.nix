{ fetchFromGitHub }:
fetchFromGitHub {
  owner = "TRaSH-Guides";
  repo = "Guides";
  rev = "7316a2b6b9b81dd228512cfcd2a4de8698c7250a";
  sparseCheckout = [
    "docs/json"
    "metadata.json"
  ];
  hash = "sha256-RLDiISeyBcKEmPlnglOxbAS/hUWbvkW6OtHwdky/8fc=";
}
