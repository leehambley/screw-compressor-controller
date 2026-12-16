# Housing

The housing for the controller, modelled in FreeCAD 26.

| File | What |
|---|---|
| `Adapter Place ES3000.FCStd` | the FreeCAD model (PartDesign body: pad, fillet, chamfer, pockets) |
| `adapter-place-ES3000.step` | the same body exported as STEP, for other CAD or for [stepline](../tools/stepline/) |

Overall size 147.8 × 147.8 × 52 mm. Renders are in the [top-level README](../README.md#housing).

Re-export the STEP after editing the model (FreeCAD's command-line build):

```sh
/Applications/FreeCAD.app/Contents/Resources/bin/freecadcmd -c "
import FreeCAD, Import
doc = FreeCAD.openDocument('Housing/Adapter Place ES3000.FCStd')
Import.export([doc.getObject('Body')], 'Housing/adapter-place-ES3000.step')"
```
