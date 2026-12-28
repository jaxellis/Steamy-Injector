using SFP.Models.Injection.Config;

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

    public static void Run()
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
        Console.WriteLine(times[10].ToString(System.Globalization.CultureInfo.InvariantCulture));
    }
}
