cask "finderstat" do
  version "4.0.0"
  sha256 :no_check # Replace with release SHA-256 from SHA256SUMS.txt

  url "https://github.com/cwmoriarty/finderstat/releases/download/v#{version}/FinderStat-#{version}-arm64.dmg",
      verified: "github.com/cwmoriarty/finderstat/"
  name "FinderStat"
  desc "Storage visualizer and duplicate finder for macOS"
  homepage "https://dirstat.app"

  depends_on macos: ">= :ventura"
  depends_on arch: :arm64

  app "FinderStat.app"
  binary "#{appdir}/FinderStat.app/Contents/MacOS/finderstat"

  zap trash: [
    "~/Library/Application Support/FinderStat",
    "~/Library/Caches/com.cwmoriarty.finderstat",
    "~/Library/WebKit/com.cwmoriarty.finderstat",
  ]
end
