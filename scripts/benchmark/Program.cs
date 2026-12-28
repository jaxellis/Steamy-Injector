using System.Diagnostics;
using System.Text.Json;
using PuppeteerSharp;
using SFP.Models.Injection.Config;

static partial class Program
{
    const string Library = "https://steamloopback.host/index.html";
    const string Sheet = "https://steamloopback.host/skins/test/libraryroot.custom.css";
    // Selector from beallio/steamui-watch's decky_css_classes_keys.json.
    const string Html = "<title>Steam</title><div class='E9TkPRCA_LibraryItemBox'></div>";
    const string Css = ".E9TkPRCA_LibraryItemBox { --benchmark: applied; }";

    static async Task Main(string[] args)
    {
        if (args[0] == "match") { Match.Run(); return; }
        if (args[0] == "worker")
        {
            var browser = await Puppeteer.ConnectAsync(new ConnectOptions {
                BrowserWSEndpoint = Environment.GetEnvironmentVariable("BENCH_ENDPOINT"),
                DefaultViewport = null, EnqueueAsyncMessages = true, EnqueueTransportMessages = true
            });
            var page = (await browser.PagesAsync()).Single(p => p.Url == Library);
            Console.WriteLine("ready");
            while (Console.ReadLine() == "inject")
            {
                await ProcessFrame(page.MainFrame);
                Console.WriteLine("done");
            }
            browser.Disconnect();
            return;
        }

        await using var chrome = await Puppeteer.LaunchAsync(new LaunchOptions {
            ExecutablePath = args[0], Headless = true, Args = ["--headless=new", "--disable-background-networking"]
        });
        var fixture = await chrome.NewPageAsync();
        await fixture.SetRequestInterceptionAsync(true);
        fixture.Request += async (_, e) => {
            if (e.Request.Url == Library)
                await e.Request.RespondAsync(new ResponseData { ContentType = "text/html", Body = Html });
            else if (e.Request.Url == Sheet)
                await e.Request.RespondAsync(new ResponseData { ContentType = "text/css", Body = Css });
            else await e.Request.AbortAsync();
        };
        await fixture.GoToAsync(Library);
        var sfp = new List<Usage>();
        var rust = new List<Usage>();
        for (int i = 0; i < 3; i++)
        {
            foreach (bool isRust in i == 1 ? new[] { true, false } : new[] { false, true })
            {
                Console.Error.WriteLine($"Run {i+1}/3: {(isRust ? "Steamy Injector" : "SFP")}");
                var usage = await Measure(fixture, chrome.WebSocketEndpoint, isRust ? args[1] : null);
                (isRust ? rust : sfp).Add(usage);
            }
        }
        Console.WriteLine(JsonSerializer.Serialize(new { sfp, rust }));
    }

    record Usage(double IdleRam, double IdleCpu, double ActiveRam, double ActiveCpu, int Count);

    static async Task<Usage> Measure(IPage page, string endpoint, string? rust)
    {
        var start = new ProcessStartInfo(rust ?? Environment.ProcessPath!) {
            UseShellExecute = false, RedirectStandardInput = true, RedirectStandardOutput = true,
            Arguments = rust == null ? "worker" : "benchmark_css_worker --ignored --nocapture"
        };
        start.Environment["BENCH_ENDPOINT"] = endpoint;
        start.Environment["BENCH_TARGET"] = page.Target.TargetId;
        using var worker = Process.Start(start)!;
        try
        {
            using var limit = new CancellationTokenSource(TimeSpan.FromSeconds(45));
            async Task<string> Read() => await worker.StandardOutput.ReadLineAsync(limit.Token)
                ?? throw new Exception("Worker exited unexpectedly");
            while (await Read() != "ready") { }
            async Task Inject()
            {
                await worker.StandardInput.WriteLineAsync("inject");
                if (await Read() != "done") throw new Exception("Injection failed");
                // Confirm the browser applied the rule, then clear it for the next pass.
                await page.EvaluateExpressionAsync("""
                    (async () => {
                        const link = document.querySelector('link[rel=stylesheet]');
                        if (!link) throw Error('Missing stylesheet');
                        if (!link.sheet) await new Promise((resolve, reject) => {
                            link.onload = resolve;
                            link.onerror = () => reject(Error('CSS load failed'));
                        });
                        const item = document.querySelector('div');
                        if (getComputedStyle(item).getPropertyValue('--benchmark').trim() !== 'applied')
                            throw Error('CSS did not apply');
                        link.remove();
                    })()
                    """).WaitAsync(TimeSpan.FromSeconds(5));
            }
            for (int i = 0; i < 30; i++) await Inject();
            await Task.Delay(1000);
            async Task<(double ram, double cpu, int count)> Sample(bool active)
            {
                worker.Refresh();
                var baseline = worker.TotalProcessorTime;
                var timer = Stopwatch.StartNew();
                var samples = new List<long>();
                int count = 0;
                for (int tick = 1; tick <= 50; tick++)
                {
                    if (active)
                        for (int i = 0; i < 10; i++) { await Inject(); count++; }
                    int remaining = tick * 100 - (int)timer.ElapsedMilliseconds;
                    if (remaining > 0) await Task.Delay(remaining);
                    worker.Refresh();
                    samples.Add(worker.WorkingSet64);
                }
                if (timer.ElapsedMilliseconds > 5100) throw new Exception("Could not sustain the benchmark rate");
                worker.Refresh();
                double cpu = (worker.TotalProcessorTime - baseline).TotalSeconds;
                return (samples.Average() / 1048576, 100 * cpu / timer.Elapsed.TotalSeconds / Environment.ProcessorCount, count);
            }
            var idle = await Sample(false);
            var active = await Sample(true);
            worker.StandardInput.Close();
            await worker.WaitForExitAsync(limit.Token);
            if (worker.ExitCode != 0) throw new Exception("Worker failed");
            return new(idle.ram, idle.cpu, active.ram, active.cpu, active.count);
        }
        finally { if (!worker.HasExited) worker.Kill(); }
    }
}
