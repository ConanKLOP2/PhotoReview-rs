using System.Text.Json.Nodes;
using PhotoReview.Imaging.Decoding;

// ReadGcMemoryInfo is deliberately NOT called (machine dependent).

// W4-07b: MemoryHeadroom.HasHeadroom / OutputHasHeadroom and the two public constants.
static partial class Commands
{
    /// <summary>
    /// Cases {name, fn: "has"|"output", value, total, load} (all long). Result: first row {name:"constants", guard_threshold_bytes, output_peak_factor},
    /// then each case echoed with "fits".
    /// </summary>
    public static JsonArray MemoryHeadroomCases(JsonObject inputs)
    {
        var result = new JsonArray
        {
            new JsonObject
            {
                ["name"] = "constants",
                ["guard_threshold_bytes"] = MemoryHeadroom.GuardThresholdBytes,
                ["output_peak_factor"] = MemoryHeadroom.OutputPeakFactor,
            },
        };
        foreach (var node in inputs["cases"]!.AsArray())
        {
            var c = node!.AsObject();
            var fn = c["fn"]!.GetValue<string>();
            var value = c["value"]!.GetValue<long>();
            var total = c["total"]!.GetValue<long>();
            var load = c["load"]!.GetValue<long>();
            var fits = fn switch
            {
                "has" => MemoryHeadroom.HasHeadroom(value, total, load),
                "output" => MemoryHeadroom.OutputHasHeadroom(value, total, load),
                _ => throw new ArgumentException("unknown fn " + fn),
            };
            result.Add(new JsonObject
            {
                ["name"] = c["name"]!.GetValue<string>(),
                ["fn"] = fn,
                ["value"] = value,
                ["total"] = total,
                ["load"] = load,
                ["fits"] = fits,
            });
        }
        return result;
    }
}
