using System;
using Microsoft.UI.Xaml;

namespace CompactDiscArchive;

public partial class App : Application
{
    private MainWindow window;

    public App() => InitializeComponent();

    protected override async void OnLaunched(LaunchActivatedEventArgs args)
    {
        if (Environment.GetCommandLineArgs() is [_, "--smoke-test"])
        {
            try
            {
                Environment.ExitCode = await Smoke.RunTests();
            }
            catch (Exception error)
            {
                Console.Error.WriteLine(error);
                Environment.ExitCode = 1;
            }
            Exit();
            return;
        }
        window = new MainWindow();
        window.Activate();
    }
}
