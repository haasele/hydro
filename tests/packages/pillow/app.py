import io

from PIL import Image, ImageDraw, ImageFilter

image = Image.new("RGB", (8, 8), (10, 20, 30))
draw = ImageDraw.Draw(image)
draw.rectangle([1, 1, 5, 5], fill=(255, 0, 0))
draw.line([0, 0, 7, 7], fill=(0, 255, 0))
print("size", image.size, image.mode)
print("pixel", image.getpixel((1, 1)))
print("crop", image.crop((0, 0, 4, 4)).size)
print("resize", image.resize((4, 4)).size)
print("filter", image.filter(ImageFilter.BLUR).size)
print("convert", image.convert("L").getpixel((1, 1)))

buffer = io.BytesIO()
image.save(buffer, format="PNG")
print("png_header", buffer.getvalue()[:4])
print("png_bytes", len(buffer.getvalue()) > 50)
rerun = Image.open(io.BytesIO(buffer.getvalue()))
print("roundtrip", rerun.size, rerun.mode)
