# PowerShell 7 and .NET 10 SDK. No Steam client or app launches.
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path $PSScriptRoot -Parent)
try {
    $dir = New-Item -ItemType Directory -Force -Path target/comparison
    $config = Join-Path $dir 'SfpConfig.cs'
    $url = 'https://raw.githubusercontent.com/PhantomGamers/SFP/0.0.72/SFP/Models/Injection/Config/SfpConfig.cs'
    Invoke-WebRequest $url -OutFile $config
    if ((Get-FileHash $config).Hash -ne 'D2619E54D8FD32B687C963D5D8B20DA7EAC94AE16C0D7AC6EA9DB6FFF2AD0B1F') {
        throw 'Unexpected SFP source checksum'
    }

    # Keep the original default rules and regex implementation. Omit file
    # loading and UI dependencies. Model the title-only path of ProcessFrame.
    $source = Get-Content -Raw -LiteralPath $config
    $program = Join-Path $dir 'Match.cs'
    $rules = $source.Substring(0, $source.IndexOf('public static SfpConfig GetConfig('))
    $rules.Replace('[JsonIgnore] private static SfpConfig? s_sfpConfig;', '') + @'
}

static class Match
{
    static PatchEntry? Pick(PatchEntry[] patches, string title)
    {
        foreach (var patch in patches)
        {
            var pattern = patch.MatchRegexString;
            if (title.Equals("SharedJSContext", StringComparison.InvariantCultureIgnoreCase)
                && !pattern.Contains("SharedJSContext", StringComparison.InvariantCultureIgnoreCase))
                continue;
            if (pattern.StartsWith('.') || pattern.StartsWith('#') || pattern.StartsWith('['))
                throw new Exception("Unexpected selector");
            if (patch.MatchRegex.IsMatch(title)) return patch;
        }
        return null;
    }

    static void Main()
    {
        var rules = SfpConfig.DefaultConfig.Patches.ToArray();
        var times = new List<double>();
        for (int batch = 0; batch < 51; batch++)
        {
            var timer = System.Diagnostics.Stopwatch.StartNew();
            for (int i = 0; i < 100_000; i++)
                if (Pick(rules, "Steam")?.TargetCss != "libraryroot.custom.css")
                    throw new Exception("Wrong patch");
            if (batch >= 30) times.Add(timer.Elapsed.TotalMilliseconds);
        }
        times.Sort();
        Console.WriteLine($"SFP rules: median of 21 batches of 100,000 matches: {times[10]:F3} ms");
    }
}
'@ | Set-Content -LiteralPath $program -Encoding utf8
    dotnet run --file $program --configuration Release -p:PublishAot=false
    if ($LASTEXITCODE) { throw 'SFP benchmark failed' }
    cargo test --release --locked measure_title_matching -- --ignored --nocapture
    if ($LASTEXITCODE) { throw 'Rust benchmark failed' }
} finally {
    Pop-Location
}
